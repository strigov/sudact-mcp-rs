//! `serve --transport stdio` как отдельный процесс: остановка по SIGTERM и
//! SIGINT, пока стандартный ввод открыт (клиент или надзиратель не закрыл
//! канал). Без `--data-dir` хранилище в памяти; к sudact запросов нет.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Запущенный сервер: ввод остаётся открытым, журнал читается построчно.
struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    log: mpsc::Receiver<String>,
}

fn start() -> Server {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sudact-mcp-rs"))
        .args(["serve", "--transport", "stdio"])
        .env_remove("SUDACT_DATA_DIR")
        .env_remove("SUDACT_INSTRUCTIONS_FILE")
        .env_remove("SUDACT_TOOLS")
        .env_remove("SUDACT_PROFILE")
        .env("RUST_LOG", "info")
        .env("SUDACT_LOG_FORMAT", "text")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("сервер запущен");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let stderr = BufReader::new(child.stderr.take().expect("stderr"));
    let (tx, log) = mpsc::channel();
    std::thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut s = Server {
        child,
        stdin,
        stdout,
        log,
    };
    s.wait_log("MCP по stdio");
    // Обработчик сигналов ставится в фоновой задаче сразу после этой строки.
    std::thread::sleep(Duration::from_millis(500));
    s
}

impl Server {
    fn wait_log(&mut self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.log.recv_timeout(left) {
                Ok(line) if line.contains(needle) => return,
                Ok(_) => {}
                Err(e) => panic!("в журнале нет «{needle}»: {e}"),
            }
        }
    }

    fn signal(&self, sig: &str) {
        let ok = Command::new("kill")
            .args([sig, &self.child.id().to_string()])
            .status()
            .expect("kill")
            .success();
        assert!(ok, "сигнал не отправлен");
    }

    /// Ждёт выхода процесса не дольше `limit`; не вышел — убивает и падает.
    fn exit_within(mut self, limit: Duration) -> ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(st) = self.child.try_wait().expect("состояние процесса") {
                drop(self.stdin);
                return st;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("процесс не завершился за {limit:?} после сигнала при открытом stdin");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn handshake(&mut self) {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
        writeln!(self.stdin, "{init}").expect("initialize");
        self.stdin.flush().expect("flush");
        let mut line = String::new();
        self.stdout
            .read_line(&mut line)
            .expect("ответ на initialize");
        assert!(line.contains("\"id\":1"), "{line}");
        writeln!(
            self.stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .expect("initialized");
        self.stdin.flush().expect("flush");
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
fn sigterm_before_initialize_stops_promptly() {
    let s = start();
    s.signal("-TERM");
    let st = s.exit_within(Duration::from_secs(10));
    assert!(st.success(), "{st:?}");
}

#[test]
fn sigterm_after_initialize_stops_promptly() {
    let mut s = start();
    s.handshake();
    s.signal("-TERM");
    let st = s.exit_within(Duration::from_secs(10));
    assert!(st.success(), "{st:?}");
}

#[test]
fn sigint_after_initialize_stops_promptly() {
    let mut s = start();
    s.handshake();
    s.signal("-INT");
    let st = s.exit_within(Duration::from_secs(10));
    assert!(st.success(), "{st:?}");
}
