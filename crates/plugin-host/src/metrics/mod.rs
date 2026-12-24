//! Metrics this plugin provides.
//!
//! Rationale: one module per metric, as in the other plugins, plus the
//! helpers they share. There are seven: `exporter` owns the scrape;
//! `cpu`, `memory`, `disk_space`, `disk_io` and `service` read it; and
//! `traffic` scrapes its own URL, which may be the exporter's.

pub mod common;
pub mod cpu;
pub mod disk_io;
pub mod disk_space;
pub mod exporter;
pub mod forecast;
pub mod memory;
pub mod readings;
pub mod service;
pub mod traffic;
