use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(super) struct Recovery {
    marker: PathBuf,
    request: PathBuf,
    pub enabled: bool,
}

impl Recovery {
    pub fn new(profile: &Path) -> Self {
        let mut recovery = Self {
            marker: profile.with_extension("desktop-hidden"),
            request: profile.with_extension("desktop-reopen"),
            enabled: false,
        };
        recovery.stop();
        recovery
    }

    pub fn start(&mut self) -> io::Result<()> {
        if !self.enabled {
            File::create_new(&self.marker)?;
            self.enabled = true;
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        self.enabled = false;
        let _ = fs::remove_file(&self.marker);
        let _ = fs::remove_file(&self.request);
    }

    pub fn requested(&self) -> bool {
        self.enabled && fs::remove_file(&self.request).is_ok()
    }

    pub fn request(profile: &Path) -> bool {
        profile.with_extension("desktop-hidden").is_file()
            && match File::create_new(profile.with_extension("desktop-reopen")) {
                Ok(_) => true,
                Err(error) => error.kind() == io::ErrorKind::AlreadyExists,
            }
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.stop();
    }
}
