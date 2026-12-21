//! The screens app's engine: plays games in its own Chrome, fixes their missing
//! files, judges and uploads screenshots, in a loop with no input. See
//! bsfg spec/browser-screens.md, "Screens app".

use std::sync::Arc;

pub mod ai;
pub mod ai_client;
pub mod api;
pub mod awake;
pub mod border;
pub mod chrome;
pub mod curate;
pub mod health;
pub mod images;
pub mod js;
pub mod memory;
pub mod monitor;
pub mod mosaic;
pub mod art;
pub mod art_lists;
pub mod ocr;
pub mod player;
pub mod select;
pub mod shots;
pub mod tab;
pub mod vision;
pub mod worker;

/// Where a worker's log lines go (the UI's log, the run's log).
pub type Log = Arc<dyn Fn(String) + Send + Sync>;
