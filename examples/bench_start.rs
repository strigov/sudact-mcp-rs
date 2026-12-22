//! Замер старта сервера по этапам без сети: справочники, хранилище, клиент sudact.
//! Для сравнения версий запускайте один и тот же пример в режиме release.
use std::time::Instant;

use sudact_mcp::domain::Dicts;
use sudact_mcp::parse;
use sudact_mcp::store::{Store, StoreConfig};
use sudact_mcp::upstream::{Interpreters, SudactClient, UpstreamConfig};

fn stage<T>(name: &str, run: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let v = run();
    println!("{name} — {} мкс", start.elapsed().as_micros());
    v
}

fn client() -> SudactClient {
    SudactClient::new(
        UpstreamConfig::default(),
        Interpreters {
            ajax: parse::interpret_ajax,
            sync: parse::interpret_sync,
        },
    )
    .expect("настройки по умолчанию верны")
}

fn main() {
    stage("Справочники", || Dicts::embedded().clone());
    let _store = stage("Хранилище в памяти", || {
        Store::open(None, StoreConfig::default()).expect("хранилище")
    });
    let _first = stage("Клиент sudact, первый", client);
    let _second = stage("Клиент sudact, второй", client);
}
