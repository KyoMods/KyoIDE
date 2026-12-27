use zeroize::Zeroizing;

use crate::error::{KyoError, KyoResult};

/// Abstraction over OS credential storage:
/// - Linux: Secret Service via D-Bus (`zbus`)
/// - Windows: Windows Credential Manager
pub trait SecretStore: Send + Sync {
    fn set_secret(&self, key: &str, value: &Zeroizing<String>) -> KyoResult<()>;
    fn get_secret(&self, key: &str) -> KyoResult<Option<Zeroizing<String>>>;
    fn delete_secret(&self, key: &str) -> KyoResult<()>;
}

pub struct KeyringSecretStore {
    pub service_name: String,
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self {
            service_name: "com.kyoide.desktop".to_owned(),
        }
    }
}

impl KeyringSecretStore {
    pub fn new(service_name: impl Into<String>) -> Self {
        Self {
            service_name: service_name.into(),
        }
    }

    fn entry(&self, key: &str) -> KyoResult<keyring::Entry> {
        keyring::Entry::new(&self.service_name, key).map_err(|e| KyoError::Secret {
            code: "SEC_ENTRY_FAILED",
            message: e.to_string(),
        })
    }
}

impl SecretStore for KeyringSecretStore {
    fn set_secret(&self, key: &str, value: &Zeroizing<String>) -> KyoResult<()> {
        let entry = self.entry(key)?;
        entry.set_password(value.as_str()).map_err(|e| KyoError::Secret {
            code: "SEC_SET_FAILED",
            message: e.to_string(),
        })
    }

    fn get_secret(&self, key: &str) -> KyoResult<Option<Zeroizing<String>>> {
        let entry = self.entry(key)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(KyoError::Secret {
                code: "SEC_GET_FAILED",
                message: e.to_string(),
            }),
        }
    }

    fn delete_secret(&self, key: &str) -> KyoResult<()> {
        let entry = self.entry(key)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(KyoError::Secret {
                code: "SEC_DELETE_FAILED",
                message: e.to_string(),
            }),
        }
    }
}
