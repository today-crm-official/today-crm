//! HEALTHCHECK образа. Без HTTP-клиента: проверка идёт раз в 30 секунд и не должна занимать память рядом с CRM.
use super::Result;
use std::{
    env,
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
    time::Duration,
};

// Docker ждёт 5 секунд. Уходим раньше, чтобы причина попала в журнал проверки.
const LIMIT: Duration = Duration::from_secs(4);

pub fn run() -> Result<()> {
    // Тот же порт, что займёт сервер: пусто и 0 означают 3001.
    let port = match env::var("PORT").unwrap_or_default().parse() {
        Ok(port) if port > 0 => port,
        _ => 3001,
    };
    let status = ask(port).map_err(|e| format!("CRM не отвечает: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(format!("CRM ответила {status}").into());
    }
    Ok(())
}

fn ask(port: u16) -> std::io::Result<u16> {
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), LIMIT)?;
    stream.set_read_timeout(Some(LIMIT))?;
    stream.set_write_timeout(Some(LIMIT))?;
    // Одной записью: write! по частям может застать соединение уже закрытым.
    let request =
        format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;
    // «HTTP/1.1 200»: дальше первой строки ответ не нужен.
    let mut head = [0; 12];
    stream.read_exact(&mut head)?;
    std::str::from_utf8(&head)
        .ok()
        .and_then(|head| head.strip_prefix("HTTP/1.1 "))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| std::io::Error::other("непонятный ответ"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn answer(text: &'static str) -> std::io::Result<u16> {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut request = [0; 256];
            let n = stream.read(&mut request).unwrap();
            assert!(request[..n].starts_with(b"GET /api/status HTTP/1.1\r\n"));
            stream.write_all(text.as_bytes()).unwrap();
        });
        let status = ask(port);
        thread.join().unwrap();
        status
    }

    #[test]
    fn first_line() {
        assert_eq!(answer("HTTP/1.1 200 OK\r\n\r\n").unwrap(), 200);
        assert_eq!(answer("HTTP/1.1 503 \r\n\r\n").unwrap(), 503);
        assert!(answer("HTTP/1.1 ok").is_err());
        assert!(answer("").is_err());
    }
}
