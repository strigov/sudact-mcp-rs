//! `sudact-mcp-rs` — MCP-сервер для поиска судебной практики РФ на sudact.ru.
//!
//! Слои (architecture.md, 4): `domain` → `parse` → `upstream` → `store` →
//! `services` / `sampling` → `mcp` → `http`; `export` — набор файлов выгрузки
//! актов и его доставка (папка, ссылки), его зовут `services` и `http`.
//! Правило зависимостей: `domain`, `parse`, `sampling` не зависят от `rmcp`,
//! `axum`, `reqwest`.

pub mod api;
pub mod app;
pub mod assets;
pub mod cli;
pub mod config;
pub mod domain;
pub mod export;
pub mod http;
pub mod mcp;
pub mod parse;
pub mod sampling;
pub mod service;
pub mod services;
pub mod store;
pub mod upstream;
