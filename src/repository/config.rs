use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoConfig {
    pub url:        Option<String>,
    pub username:   Option<String>,
    pub password:   Option<String>,
    pub database:   Option<String>,
    pub schema:     Option<String>,
}