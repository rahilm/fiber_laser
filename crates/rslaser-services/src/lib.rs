//! `rslaser-services`: application services layer combining typed config, CoW document &
//! bounded undo/redo, 2-stage preview + Rayon job compilation cache, SQLite technology
//! store, 4-level inheritance, shop-floor workflows (orders, intake, material gate, queue,
//! remnants, parts, repair, production guard), guided procedures, practice lessons, units,
//! PBKDF2 user modes, command registry, workspaces, and `wasmtime 52.0` WIT plugin sandbox.

pub mod alarm_history;
pub mod commands;
pub mod config;
pub mod costing;
pub mod document;
pub mod inheritance;
pub mod intake;
pub mod jobs;
pub mod material_check;
pub mod nesting;
pub mod orders;
pub mod parts;
pub mod plugin_manager;
pub mod plugin_ui;
pub mod practice;
pub mod preview;
pub mod procedures;
pub mod production;
pub mod queue;
pub mod remnants;
pub mod repair;
pub mod resume_point;
pub mod technology;
pub mod thickness;
pub mod undo;
pub mod units;
pub mod usermodes;
pub mod wasm_plugins;
pub mod workspaces;
