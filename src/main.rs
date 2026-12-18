mod config;
mod controller;
mod model;
mod repository;
mod service;

use std::sync::Arc;
use tokio::task::JoinHandle;
use config::AppConfig;
use repository::{Repo, RepoConfig};

async fn ctrl_c_task() -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.unwrap();
    })
}

#[tokio::main]
async fn main() {
    let cfg = match AppConfig::load() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("Configuration error: {e}");
            std::process::exit(1);
        }
    };

    let repo_cfg = RepoConfig {
        url: Some(cfg.db_path.clone()),
        schema: Some("strealome".to_string()),
        username: None,
        password: None,
        database: None,
    };

    let repo = match Repo::open(&repo_cfg) {
        Ok(repo) => repo,
        Err(e) => {
            eprintln!("Failed to open repository: {e}");
            std::process::exit(1);
        }
    };

    let mut serve_task = controller::listen(
        &cfg.bind_addr,
        Arc::new(repo),
        cfg.jwt_secret.clone(),
        cfg.jwt_exp_duration(),
        cfg.jwt_long_exp_duration(),
    ).await;
    
    let mut ctrl_c_task = ctrl_c_task().await;
    
    tokio::select! {
        _ = &mut ctrl_c_task => {
            println!("Ctrl-C received, shutting down.");
            serve_task.abort()
        },
        res = &mut serve_task => {
            println!("Server stopped.");
            if let Err(e) = res.unwrap() {
                println!("Server error: {}", e);
            }
            ctrl_c_task.abort()
        }
    }
}
