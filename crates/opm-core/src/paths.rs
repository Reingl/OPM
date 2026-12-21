use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    if let Ok(path) = std::env::var("OPM_DATA_DIR") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }

    if let Ok(path) = std::env::var("XDG_DATA_HOME") {
        if !path.trim().is_empty() {
            return PathBuf::from(path).join("opm");
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/opm");
    }

    PathBuf::from(".opm-data")
}
