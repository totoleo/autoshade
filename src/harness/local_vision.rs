//! Per-editor ownership of the optional Seppia server. The external loopback
//! endpoint has a different owner and is never terminated by the editor.
use super::{PiChild, ProcessCommand, dialogue::Refusal};
use crate::config::LocalVision;
use anyhow::{Context, Result, ensure};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Stdio;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

pub struct LocalModel {
    pub settings: LocalVision,
    cached: Mutex<Option<Server>>,
}

pub(super) struct Server {
    process: PiChild,
    port: u16,
}

impl LocalModel {
    pub fn load() -> Self {
        Self {
            settings: crate::config::load_local_settings().local_vision.unwrap_or_default(),
            cached: Mutex::new(None),
        }
    }

    pub fn valid_files(settings: &LocalVision) -> bool {
        [&settings.server, &settings.model, &settings.projection].iter().all(|s| {
            let path = Path::new(s.trim());
            path.is_absolute() && path.is_file()
        })
    }

    /// A cold edit owns its server until the dialogue ends. Only a ready
    /// server may be handed back to the window for subsequent requests.
    pub(super) fn connect(
        &self,
        cmd: &mut ProcessCommand,
        cancel: &AtomicBool,
        loading: impl FnOnce(),
    ) -> Result<Option<Server>> {
        let mut cache = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let server = if let Some(mut server) = cache.take()
            && server.process.child.try_wait()?.is_none()
        {
            server
        } else {
            loading();
            self.start(cancel).context(Refusal::Local)?
        };
        cmd.env_remove("DEEPSEEK_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("AUTOSHADE_DIALOGUE_READY_BY")
            .env("AUTOSHADE_DIALOGUE_PORT", server.port.to_string())
            .env("AUTOSHADE_DIALOGUE_MODEL", "autoshade-local");
        if self.settings.keep_loaded {
            *cache = Some(server);
            Ok(None)
        } else {
            Ok(Some(server))
        }
    }

    fn start(&self, cancel: &AtomicBool) -> Result<Server> {
        let files = &self.settings;
        ensure!(Self::valid_files(files), "missing local model files");
        let root = crate::store::store_root().join("local-vision");
        std::fs::create_dir_all(&root)?;
        let log = std::fs::File::create(root.join("server.log"))?;
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        let mut cmd = crate::windowless_command(files.server.trim());
        cmd.current_dir(&root)
            .env_remove("OPENAI_API_KEY")
            .env_remove("DEEPSEEK_API_KEY")
            .args([
                "serve",
                files.model.trim(),
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--model-id",
                "autoshade-local",
                "--cors-origin",
                "off",
                "--temperature",
                "0",
                "--ctx",
                "16384",
                "--vision",
                files.projection.trim(),
                "--drafter",
                "none",
                "--quant",
                "kv=int8,dense=int8,vision=int8",
                "--kv-disk",
                "off",
                "--kv-host-budget",
                "off",
                "--prefill-chunk",
                "512",
                "--qcache-dir",
            ])
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        let mut process = PiChild::start(&mut cmd)?;
        let url = format!("http://127.0.0.1:{port}/v1/models");
        let http = ureq::AgentBuilder::new().redirects(0).timeout(Duration::from_millis(500)).build();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) && !cancel.load(Ordering::Relaxed) {
            ensure!(process.child.try_wait()?.is_none(), "local server exited");
            if let Ok(response) = http.get(&url).call()
                && response.status() == 200
                && let Ok(body) = response.into_json::<serde_json::Value>()
                && body["data"].as_array().is_some_and(|items| items.iter().any(|m| m["id"] == "autoshade-local"))
            {
                return Ok(Server { process, port });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("local model startup stopped or timed out")
    }
}
