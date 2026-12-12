//! Локальный замер поиска и чтения окна без сети, SQLite и разбора HTML.
//! Для сравнения версий запускайте один и тот же пример в режиме release.
use std::hint::black_box;
use std::time::Instant;

use sudact_mcp::parse::{find_fragments, slice_chars};

fn measure<T>(name: &str, run: impl Fn() -> T) {
    const RUNS: u32 = 10;
    black_box(run());
    let mut times = [0; 13];
    for t in &mut times {
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(run());
        }
        *t = (start.elapsed() / RUNS).as_micros();
    }
    times.sort_unstable();
    println!("{name} — {} мкс", times[times.len() / 2]);
}

fn main() {
    let text =
        "Суд рассмотрел условия договора. В заявлении о взыскании указываются даты и суммы.\n"
            .repeat(4000);
    let sparse = format!("Суд\n\nрешил: {}", "договор ".repeat(180)).repeat(240);
    println!(
        "Символов в основном тексте {}, в тексте с редкими совпадениями {}.",
        text.chars().count(),
        sparse.chars().count()
    );
    measure("Фраза отсутствует", || {
        find_fragments(black_box(&text), "зачёт требований", 300, 10)
    });
    measure(
        "Первые 10 раздельных фрагментов",
        || find_fragments(black_box(&sparse), "суд решил", 300, 10),
    );
    measure(
        "Частые совпадения, одно общее окно",
        || find_fragments(black_box(&text), "договор", 300, 10),
    );
    measure(
        "Окно из 30 000 символов с позиции 275 000",
        || slice_chars(black_box(&text), 275_000, 30_000),
    );
}
