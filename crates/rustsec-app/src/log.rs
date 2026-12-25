//! The log: what Rustsec did, for finding out what went wrong. It never outgrows two small files.

use std::fs::{rename, File};
use std::io::{Result, Write};
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing_subscriber::EnvFilter;

const ROOM: u64 = 2 << 20;

/// From here on everything goes into the file, crashes too: there is no console that could show them.
pub fn start(folder: &Path) -> Result<()> {
    let log = Log::open(folder.join("rustsec.log"))?;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,rustsec=info,rustsec_net=info,rustsec_capture=info".into());
    tracing_subscriber::fmt().with_writer(Mutex::new(log)).with_ansi(false).with_env_filter(filter).init();
    let usual = panic::take_hook();
    panic::set_hook(Box::new(move |crash| {
        tracing::error!("{crash}");
        usual(crash);
    }));
    Ok(())
}

struct Log {
    path: PathBuf,
    file: File,
    room: u64,
}

impl Log {
    fn open(path: PathBuf) -> Result<Self> {
        let file = File::options().append(true).create(true).open(&path)?;
        let room = ROOM.saturating_sub(file.metadata()?.len());
        Ok(Self { path, file, room })
    }
}

impl Write for Log {
    fn write(&mut self, line: &[u8]) -> Result<usize> {
        if line.len() as u64 > self.room {
            rename(&self.path, self.path.with_extension("old.log"))?;
            *self = Self::open(self.path.clone())?;
        }
        let written = self.file.write(line)?;
        self.room = self.room.saturating_sub(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{metadata, read_to_string};

    #[test]
    fn the_log_stays_small_and_ends_with_the_news() {
        let folder = std::env::temp_dir().join(format!("rustsec-log-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("rustsec.log");
        let mut log = Log::open(path.clone()).unwrap();
        writeln!(log, "yesterday").unwrap();
        drop(log);
        let mut log = Log::open(path.clone()).unwrap();
        assert_eq!(read_to_string(&path).unwrap(), "yesterday\n", "starting Rustsec again lost what went wrong before");
        for i in 0..5 * ROOM / 4096 {
            writeln!(log, "{i:>4095}").unwrap();
        }
        writeln!(log, "today").unwrap();
        let files: Vec<u64> = std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).collect();
        assert!(files.len() == 2 && files.iter().all(|len| *len <= ROOM), "{files:?}");
        assert!(read_to_string(&path).unwrap().ends_with("today\n"));
        assert!(metadata(&path).unwrap().len() < files.iter().sum(), "the lines before the last cut are gone");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
