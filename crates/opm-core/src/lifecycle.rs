use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStatus {
    #[default]
    Active,
    Deprecated,
    Eol,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LifecycleInfo {
    #[serde(default)]
    pub status: LifecycleStatus,

    #[serde(default)]
    pub message: Option<String>,
}

impl LifecycleInfo {
    pub fn validate(&self) -> Result<(), String> {
        if self.status != LifecycleStatus::Active {
            match self.message.as_deref() {
                Some(message) if !message.trim().is_empty() => {}
                _ => {
                    return Err(
                        "Deprecated and EOL packages require a non-empty lifecycle message".into(),
                    );
                }
            }
        }

        Ok(())
    }

    pub fn warning(&self) -> Option<String> {
        match self.status {
            LifecycleStatus::Active => None,

            LifecycleStatus::Deprecated => Some(format!(
                "WARNING: PACKAGE DEPRECATED — {}",
                self.message
                    .as_deref()
                    .unwrap_or("This package is deprecated.")
            )),

            LifecycleStatus::Eol => Some(format!(
                "WARNING: PACKAGE END-OF-LIFE — {}",
                self.message
                    .as_deref()
                    .unwrap_or("This package is no longer maintained.")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_active() {
        let info = LifecycleInfo::default();
        assert_eq!(info.status, LifecycleStatus::Active);
        assert!(info.warning().is_none());
    }

    #[test]
    fn detects_eol() {
        let info = LifecycleInfo {
            status: LifecycleStatus::Eol,
            message: Some("No longer maintained.".into()),
        };

        assert!(info.warning().unwrap().contains("END-OF-LIFE"));
        assert!(info.validate().is_ok());
    }

    #[test]
    fn detects_deprecation() {
        let info = LifecycleInfo {
            status: LifecycleStatus::Deprecated,
            message: Some("Use the replacement package.".into()),
        };

        assert!(info.warning().unwrap().contains("DEPRECATED"));
    }

    #[test]
    fn rejects_empty_message_for_eol() {
        let info = LifecycleInfo {
            status: LifecycleStatus::Eol,
            message: None,
        };

        assert!(info.validate().is_err());
    }
}
