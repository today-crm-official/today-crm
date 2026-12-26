use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    port: u16,
    dir: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl Server {
    fn start(name: &str, prepare: impl FnOnce(&PathBuf)) -> Self {
        let dir = std::env::temp_dir().join(format!("crm-start-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let database = dir.join("crm.db");
        prepare(&database);
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let child = Command::new(env!("CARGO_BIN_EXE_today-crm-server"))
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("NODE_ENV", "test")
            .env("DATABASE_PATH", database)
            .env("UPLOAD_DIR", dir.join("uploads"))
            .env_remove("TRUST_PROXY")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Self { child, port, dir }
    }

    fn connect(&self) -> TcpStream {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(socket) = TcpStream::connect(("127.0.0.1", self.port)) {
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                return socket;
            }
            assert!(Instant::now() < end, "Сервер не открыл порт");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn ended(&mut self) -> ExitStatus {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < end, "Сервер не завершился");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn answers_on_one_connection_and_stops_by_signal() {
    let mut server = Server::start("signal", |_| ());
    let mut socket = server.connect();
    let host = "Host: crm.test\r\n";
    let last = format!("{host}Connection: close\r\n");
    // HEAD и неизвестный адрес оставляют соединение пригодным для следующего ответа.
    write!(
        socket,
        "HEAD /api/status HTTP/1.1\r\n{host}\r\nGET /api/none HTTP/1.1\r\n{host}\r\nGET /api/status HTTP/1.1\r\n{last}\r\n"
    )
    .unwrap();
    let mut text = String::new();
    socket.read_to_string(&mut text).unwrap();
    let codes: Vec<_> = text
        .match_indices("HTTP/1.1 ")
        .map(|(i, _)| &text[i + 9..i + 12])
        .collect();
    assert_eq!(codes, ["200", "404", "200"], "{text}");
    assert!(text.contains("Маршрут не найден"));
    let pid = server.child.id().to_string();
    assert!(Command::new("kill").arg(pid).status().unwrap().success());
    assert_eq!(server.ended().code(), Some(0));
}

#[test]
fn broken_database_is_an_error_at_start() {
    let mut server = Server::start("broken", |path| {
        std::fs::write(path, "не база").unwrap();
    });
    assert_eq!(server.ended().code(), Some(1));
}
