//! Opt-in, local delivery to one paired workbench. A separate credential
//! permits adding an expression only. It cannot pair a socket or control a probe.
use crate::{dap::Handled, launch::LaunchProfile, ws::Subscribed};
use axum::extract::ws::Message;
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

pub(crate) type Slot = Mutex<Option<Link>>;
pub(crate) struct Link {
    key: String,
    path: PathBuf,
    browser: mpsc::WeakSender<Message>,
    binding: Value,
}

impl Link {
    pub fn pair(
        root: &Path,
        profile: &LaunchProfile,
        socket: &mut Subscribed,
        binding: Value,
    ) -> io::Result<Arc<Slot>> {
        let browser = socket
            .outbound
            .clone()
            .ok_or_else(|| io::Error::other("no browser"))?;
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| io::Error::other("no random key"))?;
        let key = blake3::hash(&bytes).to_hex().to_string();
        let path = profile
            .cache_dir
            .join(format!("workbench-{}.json", profile.http_port));
        fs::create_dir_all(&profile.cache_dir)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // Replace a stale credential after a crash, without following links.
        let _ = fs::remove_file(&path);
        let file = options.open(&path)?;
        let link = Self {
            key,
            path,
            browser,
            binding,
        };
        serde_json::to_writer(file, &json!({"workspace":root,"ticket":link.key}))?;
        let slot = Arc::new(Mutex::new(Some(link)));
        socket.workbench = Arc::downgrade(&slot);
        Ok(slot)
    }

    pub fn send(&self, p: &Value) -> Handled {
        if p["ticket"] != self.key {
            return Err("invalid workbench ticket".into());
        }
        let expr = p["expr"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
            .ok_or("invalid expression")?;
        if !matches!(p["view"].as_str(), Some("watch" | "timeline")) {
            return Err("invalid view".into());
        }
        let msg = json!({"jsonrpc":"2.0","method":"workbench.add","params":{
            "binding":self.binding,"view":p["view"],"expr":expr
        }});
        self.browser
            .upgrade()
            .ok_or("browser closed")?
            .try_send(Message::Text(msg.to_string().into()))
            .map_err(|_| "browser unavailable")?;
        Ok(json!({"queued":true}))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
