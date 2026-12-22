//! Keeps Cloudflare DNS records pointed at the current public IP address.
//!
//! Layout: `domain` holds the decisions (pure), `ports` the interfaces it needs, `app` the synchronisation cycle,
//! `adapters` the implementations (Cloudflare API, HTTPS address sources, Kubernetes Lease, Prometheus metrics,
//! configuration). `main.rs` wires them together.

pub mod adapters;
pub mod app;
pub mod domain;
pub mod ports;
pub mod runtime;
