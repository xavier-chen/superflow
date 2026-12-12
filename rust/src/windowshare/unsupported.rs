use super::{Push, SourceInfo};
use anyhow::{Result, bail};
use quinn::Connection;

#[derive(Clone)]
pub struct Service;

impl Service {
    pub fn new(
        _enabled: bool,
        _input: bool,
        _stop: tokio::sync::watch::Receiver<u64>,
    ) -> Option<Self> {
        None
    }

    pub(crate) async fn browse(
        &self,
        _send: quinn::SendStream,
        _receive: quinn::RecvStream,
        _body: Vec<u8>,
    ) -> Result<()> {
        bail!("screen capture is unavailable on this platform")
    }

    pub(crate) async fn push(&self, _connection: &Connection, _push: Push) -> Result<()> {
        bail!("screen capture is unavailable on this platform")
    }

    pub(crate) fn list(_kind: &str) -> Result<Vec<SourceInfo>> {
        bail!("screen capture is unavailable on this platform")
    }
}
