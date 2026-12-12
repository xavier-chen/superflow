use anyhow::{Result, bail};
use quinn::Connection;

#[derive(Clone)]
pub struct Service;

impl Service {
    pub fn new(_enabled: bool, _input: bool) -> Option<Self> {
        None
    }

    pub async fn accept(&self, _connection: &Connection) -> Result<()> {
        bail!("screen capture is unavailable on this platform")
    }
}
