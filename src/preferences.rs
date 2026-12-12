use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

use orbs_ui::{FilterStore, SavedFilter};
use uuid::Uuid;

pub(crate) struct Preferences(pub PathBuf);

impl Preferences {
    fn directory(&self) -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let metadata = fs::symlink_metadata(&self.0)?;
        if !metadata.is_dir() || metadata.mode() & 0o777 != 0o700 {
            return Err(io::Error::other(
                "Use a private Orbs preferences directory.",
            ));
        }
        Ok(())
    }

    fn read(&self) -> io::Result<Vec<SavedFilter>> {
        self.directory()?;
        let path = self.0.join("filters.json");
        let meta = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        if !meta.is_file() || meta.mode() & 0o777 != 0o600 || meta.len() > 524_288 {
            return Err(io::Error::other("Unexpected saved filter file."));
        }
        let rows: Vec<(Option<String>, String)> =
            serde_json::from_reader(File::open(path)?.take(524_289)).map_err(io::Error::other)?;
        Ok(rows
            .into_iter()
            .map(|(project, query)| SavedFilter { project, query })
            .collect())
    }

    fn write(&self, filters: &[SavedFilter]) -> io::Result<()> {
        self.directory()?;
        let rows: Vec<_> = filters.iter().map(|f| (&f.project, &f.query)).collect();
        let data = serde_json::to_vec(&rows).map_err(io::Error::other)?;
        let staged = self.0.join(format!(".{}.tmp", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)?;
        file.write_all(&data)?;
        file.sync_all()?;
        fs::rename(staged, self.0.join("filters.json"))
    }
}

impl FilterStore for Preferences {
    fn load(&self) -> Result<Vec<SavedFilter>, String> {
        self.read().map_err(|e| e.to_string())
    }

    fn save(&self, filters: &[SavedFilter]) -> Result<(), String> {
        self.write(filters).map_err(|e| e.to_string())
    }
}
