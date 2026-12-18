use clap::Parser;
use serde::{Deserialize, Serialize};

/// STUN/TURN ICE server configuration returned to WebRTC clients.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
}

/// Application configuration loaded from CLI flags, environment variables, and `.env`.
#[derive(Parser, Clone, Debug)]
#[command(name = "strealome")]
pub struct AppConfig {
    #[arg(long = "bind", env = "BIND_ADDR", default_value = "127.0.0.1:56657")]
    pub bind_addr: String,

    #[arg(long = "jwt-secret", env = "JWT_SECRET")]
    pub jwt_secret: String,

    #[arg(long = "jwt-exp-mins", env = "JWT_EXP_MINS", default_value_t = 300)]
    pub jwt_exp_mins: i64,

    #[arg(long = "jwt-long-exp-days", env = "JWT_LONG_EXP_DAYS", default_value_t = 7)]
    pub jwt_long_exp_days: i64,

    #[arg(long = "db-path", env = "DB_PATH", default_value = "res/sqlite.db")]
    pub db_path: String,

    #[allow(dead_code)]
    #[arg(long = "liveion-url", env = "LIVEION_INTERNAL_URL", default_value = "http://127.0.0.1:7777")]
    pub liveion_internal_url: String,

    #[allow(dead_code)]
    #[arg(long = "liveion-secret", env = "LIVEION_SECRET")]
    pub liveion_secret: Option<String>,

    #[allow(dead_code)]
    #[arg(
        long = "stun-urls",
        env = "PUBLIC_STUN_URLS",
        default_value = "stun:stun.miwifi.com:3478,stun:stun.chat.bilibili.com:3478,stun:stun.cloudflare.com:3478"
    )]
    pub public_stun_urls: String,

    #[allow(dead_code)]
    #[arg(long = "room-release-secs", env = "ROOM_RELEASE_SECS", default_value_t = 15)]
    pub room_release_secs: u64,

    #[allow(dead_code)]
    #[arg(long = "max-cover-bytes", env = "MAX_COVER_BYTES", default_value_t = 524_288)]
    pub max_cover_bytes: usize,

    #[allow(dead_code)]
    #[arg(long = "obs-token-exp-hours", env = "OBS_TOKEN_EXP_HOURS", default_value_t = 24)]
    pub obs_token_exp_hours: i64,
}

impl AppConfig {
    /// Load `.env` (if present), parse CLI/env arguments, and validate configuration.
    pub fn load() -> Result<Self, String> {
        dotenvy::dotenv().ok();
        let cfg = Self::parse();
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate configuration invariants.
    pub fn validate(&self) -> Result<(), String> {
        if self.jwt_secret.trim().is_empty() {
            return Err("JWT_SECRET must not be empty or whitespace".to_string());
        }
        if self.max_cover_bytes == 0 {
            return Err("MAX_COVER_BYTES must be greater than 0".to_string());
        }
        if self.jwt_exp_mins <= 0 {
            return Err("JWT_EXP_MINS must be greater than 0".to_string());
        }
        if self.obs_token_exp_hours <= 0 {
            return Err("OBS_TOKEN_EXP_HOURS must be greater than 0".to_string());
        }
        Ok(())
    }

    /// Parse comma-separated STUN URLs into `IceServerConfig` entries.
    #[allow(dead_code)]
    pub fn ice_servers(&self) -> Vec<IceServerConfig> {
        self.public_stun_urls
            .split(',')
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(|url| IceServerConfig {
                urls: vec![url.to_string()],
            })
            .collect()
    }

    /// Standard JWT expiration duration.
    pub fn jwt_exp_duration(&self) -> chrono::Duration {
        chrono::Duration::minutes(self.jwt_exp_mins)
    }

    /// Extended ("remember me") JWT expiration duration.
    pub fn jwt_long_exp_duration(&self) -> chrono::Duration {
        chrono::Duration::days(self.jwt_long_exp_days)
    }

    /// Grace period before releasing an empty room.
    #[allow(dead_code)]
    pub fn room_release_duration(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.room_release_secs)
    }

    /// OBS publish token expiration duration.
    #[allow(dead_code)]
    pub fn obs_token_exp_duration(&self) -> chrono::Duration {
        chrono::Duration::hours(self.obs_token_exp_hours)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_defaults_and_stun_parsing() {
        let cfg = AppConfig::try_parse_from(["strealome", "--jwt-secret", "super-secret"]).unwrap();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.bind_addr, "127.0.0.1:56657");
        assert_eq!(cfg.jwt_exp_mins, 300);
        assert_eq!(cfg.jwt_long_exp_days, 7);
        assert_eq!(cfg.db_path, "res/sqlite.db");
        assert_eq!(cfg.liveion_internal_url, "http://127.0.0.1:7777");
        assert_eq!(cfg.room_release_secs, 15);
        assert_eq!(cfg.max_cover_bytes, 524_288);
        assert_eq!(cfg.obs_token_exp_hours, 24);
        assert_eq!(cfg.ice_servers().len(), 3);
    }

    #[test]
    fn test_config_rejects_blank_jwt_secret() {
        let cfg = AppConfig::try_parse_from(["strealome", "--jwt-secret", "   "]).unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn test_config_cli_flags_override_defaults() {
        let cfg = AppConfig::try_parse_from([
            "strealome",
            "--bind", "0.0.0.0:8080",
            "--jwt-secret", "k1",
            "--db-path", "/tmp/x.db",
            "--liveion-url", "http://127.0.0.1:9999",
            "--liveion-secret", "ls",
            "--stun-urls", "stun:a.example:3478, stun:b.example:3478",
            "--room-release-secs", "30",
            "--max-cover-bytes", "1024",
            "--obs-token-exp-hours", "12",
        ]).unwrap();
        assert!(cfg.validate().is_ok());
        assert_eq!(cfg.bind_addr, "0.0.0.0:8080");
        assert_eq!(cfg.liveion_secret.as_deref(), Some("ls"));
        assert_eq!(cfg.ice_servers()[0].urls, vec!["stun:a.example:3478"]);
        assert_eq!(cfg.ice_servers()[1].urls, vec!["stun:b.example:3478"]);
    }

    #[test]
    fn test_config_validation_and_edge_cases() {
        let zero_cover = AppConfig::try_parse_from([
            "strealome", "--jwt-secret", "k1", "--max-cover-bytes", "0",
        ]).unwrap();
        assert!(zero_cover.validate().is_err());

        let bad_jwt_exp = AppConfig::try_parse_from([
            "strealome", "--jwt-secret", "k1", "--jwt-exp-mins", "0",
        ]).unwrap();
        assert!(bad_jwt_exp.validate().is_err());

        let mut bad_obs_exp = AppConfig::try_parse_from([
            "strealome", "--jwt-secret", "k1", "--obs-token-exp-hours", "0",
        ]).unwrap();
        assert!(bad_obs_exp.validate().is_err());
        bad_obs_exp.obs_token_exp_hours = -1;
        assert!(bad_obs_exp.validate().is_err());

        let empty_stun = AppConfig::try_parse_from([
            "strealome", "--jwt-secret", "k1", "--stun-urls", " , , stun:c.example:3478 , ",
        ]).unwrap();
        assert!(empty_stun.validate().is_ok());
        assert_eq!(empty_stun.ice_servers(), vec![IceServerConfig {
            urls: vec!["stun:c.example:3478".to_string()],
        }]);

        assert_eq!(empty_stun.jwt_exp_duration(), chrono::Duration::minutes(300));
        assert_eq!(empty_stun.jwt_long_exp_duration(), chrono::Duration::days(7));
        assert_eq!(empty_stun.room_release_duration(), std::time::Duration::from_secs(15));
        assert_eq!(empty_stun.obs_token_exp_duration(), chrono::Duration::hours(24));
    }
}
