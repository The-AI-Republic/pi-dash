//! Configuration: connection config plus the centralized config mechanism.
//!
//! [`DbConfig`] (F-01) parses `DATABASE_URL` once at startup; the full URL
//! (with password) never reaches logs: use [`DbConfig::redacted_url`] for
//! diagnostics.
//!
//! The `config` submodules (F-03) port `pi_dash.config`: the per-key
//! env-vs-DB source [`registry`], the [`accessor`] entry point, Fernet
//! [`encryption`] for DB secrets, the [`legacy`] batch shim, and boot-time
//! [`settings`].

pub mod accessor;
pub mod encryption;
pub mod legacy;
pub mod registry;
pub mod settings;
pub mod value;

pub use accessor::{
    get_bool, get_config, get_config_with, get_env_in, get_env_with, get_int, get_many, ConfigRow,
    ConfigStore, PgConfigStore,
};
// NOTE: the accessor error is `config::accessor::ConfigError`, distinct from
// F-01's `config::ConfigError` (DbConfig failures). Both names stay stable.
pub use encryption::{derive_fernet_key, Keyring};
pub use legacy::{get_configuration_values, LegacyItem};
pub use registry::{
    global, parse_env_keys_override, try_init_global, ConfigEntry, ConfigRegistry, ConfigSource,
    ENV_KEYS_OVERRIDE_VAR, LEGACY_ENV_KEYS_OVERRIDE_VAR,
};
pub use settings::{
    is_valid_region_name, AssistantSettings, DatabaseSettings, LoopSettings, NoOverlay,
    PidashAgentSettings, Profile, RedisSettings, ReplicaSettings, RunnerSettings, SessionSettings,
    Settings, SettingsOverlay, StorageSettings, UrlSettings,
};
pub use value::ConfigValue;

/// Process-wide lock serialising tests that mutate the process environment.
/// Config tests live in several modules but share one environment; a
/// per-module lock lets cross-module tests race on the same vars (e.g.
/// `POSTHOG_API_KEY`). Every env-mutating test must hold this guard.
#[cfg(test)]
pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static ENV_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    // Ignore poisoning: a failed sibling test must not cascade.
    ENV_LOCK
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

use thiserror::Error as ThisError;

/// How to reach Postgres.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbConfig {
    url: String,
    max_connections: u32,
}

impl DbConfig {
    /// Name of the environment variable holding the connection URL.
    pub const ENV_VAR: &str = "DATABASE_URL";
    /// Environment variable holding the pool size, read at startup
    /// (default 10). Workers set it to 20 for the agent worker and 10
    /// for the general worker; unset keeps today's behaviour. The
    /// scheduler session and the job listener each hold a connection
    /// outside job work, so the pool must be comfortably above 2.
    pub const MAX_CONNECTIONS_ENV: &str = "DATABASE_MAX_CONNECTIONS";
    /// Default pool size when `DATABASE_MAX_CONNECTIONS` is unset or invalid.
    pub const DEFAULT_MAX_CONNECTIONS: u32 = 10;

    /// Parse and validate a connection URL.
    ///
    /// Only `postgres://` / `postgresql://` URLs are accepted; anything else
    /// is a startup error, not a runtime surprise.
    pub fn new(url: impl Into<String>, max_connections: u32) -> Result<Self, ConfigError> {
        let url = url.into();
        if url.is_empty() {
            return Err(ConfigError::MissingUrl);
        }
        if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
            return Err(ConfigError::UnsupportedScheme);
        }
        if max_connections == 0 {
            return Err(ConfigError::InvalidPoolSize);
        }
        Ok(Self {
            url,
            max_connections,
        })
    }

    /// Pool size from `DATABASE_MAX_CONNECTIONS`: unset, empty, unparsable,
    /// or zero fall back to `DEFAULT_MAX_CONNECTIONS` (10). Mirrors the
    /// lenient numeric parsing used elsewhere for infra tunables.
    pub fn max_connections_from_env() -> u32 {
        std::env::var(Self::MAX_CONNECTIONS_ENV)
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(Self::DEFAULT_MAX_CONNECTIONS)
    }

    /// Read the configuration from the environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        let url = std::env::var(Self::ENV_VAR).map_err(|_| ConfigError::MissingUrl)?;
        Self::new(url, Self::max_connections_from_env())
    }

    /// The connection URL, for the pool builder only.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Maximum pool size.
    pub fn max_connections(&self) -> u32 {
        self.max_connections
    }

    /// The URL with any `user:password@` credentials replaced by `***`.
    /// Safe to print in logs and startup banners.
    pub fn redacted_url(&self) -> String {
        match self.url.split_once("://") {
            Some((scheme, rest)) => match rest.split_once('@') {
                Some(_) => {
                    let host = rest.rsplit('@').next().unwrap_or(rest);
                    format!("{scheme}://***@{host}")
                }
                None => self.url.clone(),
            },
            None => self.url.clone(),
        }
    }
}

/// Why a [`DbConfig`] could not be built.
#[derive(Debug, Clone, PartialEq, Eq, ThisError)]
pub enum ConfigError {
    #[error("DATABASE_URL is missing or empty")]
    MissingUrl,
    #[error("only postgres:// connection URLs are supported")]
    UnsupportedScheme,
    #[error("pool size must be at least 1")]
    InvalidPoolSize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> DbConfig {
        DbConfig::new("postgresql://app:s3cret@db:5432/pidash", 10).expect("valid")
    }

    #[test]
    fn accepts_postgres_urls() {
        assert_eq!(config().max_connections(), 10);
        assert!(DbConfig::new("postgres://u@h/db", 1).is_ok());
    }

    #[test]
    fn rejects_empty_unsupported_and_zero_pool() {
        assert_eq!(DbConfig::new("", 5).unwrap_err(), ConfigError::MissingUrl);
        assert_eq!(
            DbConfig::new("sqlite://x.db", 5).unwrap_err(),
            ConfigError::UnsupportedScheme
        );
        assert_eq!(
            DbConfig::new("postgresql://h/db", 0).unwrap_err(),
            ConfigError::InvalidPoolSize
        );
    }

    #[test]
    fn redaction_hides_credentials_but_keeps_host() {
        let redacted = config().redacted_url();
        assert!(!redacted.contains("s3cret"), "{redacted}");
        assert!(redacted.contains("db:5432/pidash"), "{redacted}");
    }

    #[test]
    fn redaction_leaves_credential_free_urls_alone() {
        let plain = DbConfig::new("postgresql:///pidash_contract", 5).expect("valid");
        assert_eq!(plain.redacted_url(), "postgresql:///pidash_contract");
    }

    #[test]
    fn max_connections_from_env_reads_configured_pool() {
        let _guard = crate::config::env_lock();
        let saved = std::env::var(DbConfig::MAX_CONNECTIONS_ENV).ok();
        std::env::set_var(DbConfig::MAX_CONNECTIONS_ENV, "20");
        assert_eq!(DbConfig::max_connections_from_env(), 20);
        // Empty/blank/invalid falls back to the default (10).
        std::env::set_var(DbConfig::MAX_CONNECTIONS_ENV, "  ");
        assert_eq!(
            DbConfig::max_connections_from_env(),
            DbConfig::DEFAULT_MAX_CONNECTIONS
        );
        std::env::set_var(DbConfig::MAX_CONNECTIONS_ENV, "not-a-number");
        assert_eq!(
            DbConfig::max_connections_from_env(),
            DbConfig::DEFAULT_MAX_CONNECTIONS
        );
        std::env::set_var(DbConfig::MAX_CONNECTIONS_ENV, "0");
        assert_eq!(
            DbConfig::max_connections_from_env(),
            DbConfig::DEFAULT_MAX_CONNECTIONS
        );
        match saved {
            Some(value) => std::env::set_var(DbConfig::MAX_CONNECTIONS_ENV, value),
            None => std::env::remove_var(DbConfig::MAX_CONNECTIONS_ENV),
        }
        assert_eq!(
            DbConfig::max_connections_from_env(),
            DbConfig::DEFAULT_MAX_CONNECTIONS
        );
    }
}
