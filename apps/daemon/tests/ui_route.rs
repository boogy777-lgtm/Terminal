use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Guard(Child, std::path::PathBuf);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(&self.1);
        let _ = std::fs::remove_file(format!("{}-wal", self.1.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.1.display()));
    }
}

fn token(label: &str) -> String {
    format!(
        "{:016x}{:016x}{:016x}",
        RandomState::new().hash_one(label),
        RandomState::new().hash_one(label),
        RandomState::new().hash_one(label)
    )
}

fn remaining(deadline: Instant) -> Duration {
    let remaining = deadline.saturating_duration_since(Instant::now());
    assert!(!remaining.is_zero(), "UI route test deadline expired");
    remaining
}

struct Peer {
    address: SocketAddr,
    deadline: Instant,
}

impl Peer {
    fn connect(&self, token: &str, path: &str, body: &str, extra_headers: &str) -> TcpStream {
        let mut socket =
            TcpStream::connect_timeout(&self.address, remaining(self.deadline)).unwrap();
        socket
            .set_write_timeout(Some(remaining(self.deadline)))
            .unwrap();
        write!(socket, "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        socket
    }

    fn response(&self, mut socket: TcpStream) -> (u16, String) {
        let mut data = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            socket
                .set_read_timeout(Some(remaining(self.deadline)))
                .unwrap();
            let count = socket.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..count]);
            assert!(data.len() <= terminal_protocol::MAX_RESPONSE + 4096);
        }
        let text = String::from_utf8(data).unwrap();
        let (header, body) = text.split_once("\r\n\r\n").unwrap();
        (
            header.split_whitespace().nth(1).unwrap().parse().unwrap(),
            body.to_owned(),
        )
    }

    fn request(&self, token: &str, path: &str, body: &str) -> (u16, String) {
        self.response(self.connect(token, path, body, ""))
    }

    fn registered_wait(&self, client: &str, body: &str) -> TcpStream {
        loop {
            let candidate = self.connect(client, "/v1/ui/wait", body, "");
            let probe = self.connect(client, "/v1/ui/wait", body, "");
            if self.response(probe).1 == r#"{"status":"BUSY"}"# {
                return candidate;
            }
            // If the probe won the race, the candidate must have been rejected.
            assert_eq!(self.response(candidate).1, r#"{"status":"BUSY"}"#);
        }
    }
}

fn open(id: &str) -> String {
    format!(
        r#"{{"runtime":"runtime","workspace":"remote.snapshot","client":"client","view":"indicators","request_id":"{id}"}}"#
    )
}

#[test]
fn daemon_dispatch_replay_and_disconnect() {
    let deadline = Instant::now() + Duration::from_secs(20);
    let read = token("read");
    let client = token("client");
    let other = token("other");
    let sender = token("sender");
    let store = std::env::temp_dir().join(format!("ui-route-{}.sqlite", token("store")));
    let mut process = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
        .args(["--store", store.to_str().unwrap(), "--serve", "0"])
        .env("TERMINAL_READ_TOKEN", &read)
        .env("TERMINAL_UI_RUNTIME", "runtime")
        .env(
            "TERMINAL_UI_CLIENTS",
            format!(r#"{{"client":"{client}","other":"{other}"}}"#),
        )
        .env("TERMINAL_UI_OPEN_TOKEN", &sender)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = process.stderr.take().unwrap();
    let _guard = Guard(process, store);
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let address = BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| {
                line.strip_prefix("Terminal read endpoint: http://")
                    .and_then(|s| s.parse().ok())
            });
        let _ = send.send(address);
    });
    let peer = Peer {
        address: receive.recv_timeout(remaining(deadline)).unwrap().unwrap(),
        deadline,
    };
    let wait = r#"{"runtime":"runtime","workspace":"remote.snapshot","client":"client"}"#;
    assert_eq!(peer.request(&read, "/v1/ui/open", "{}").0, 401);
    assert_eq!(peer.request(&sender, "/v1/ui/open?x=1", "{}").0, 404);
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &"x".repeat(1025)).0,
        413
    );
    for (path, credential, body) in [
        (
            "/v1/ui/wait",
            client.as_str(),
            r#"["runtime","remote.snapshot","client"]"#,
        ),
        (
            "/v1/ui/open",
            sender.as_str(),
            r#"["runtime","remote.snapshot","client","summary","id"]"#,
        ),
    ] {
        assert_eq!(peer.request(credential, path, body).0, 400);
    }
    for (path, credential, body) in [
        (
            "/v1/ui/wait",
            client.as_str(),
            r#"{"runtime":"runtime","runtime":"runtime","workspace":"remote.snapshot","client":"client"}"#,
        ),
        (
            "/v1/ui/wait",
            client.as_str(),
            r#"{"runtime":"runtime","workspace":"remote.snapshot","client":"client","extra":0}"#,
        ),
        (
            "/v1/ui/open",
            sender.as_str(),
            r#"{"runtime":"runtime","runtime":"runtime","workspace":"remote.snapshot","client":"client","view":"summary","request_id":"id"}"#,
        ),
        (
            "/v1/ui/open",
            sender.as_str(),
            r#"{"runtime":"runtime","workspace":"remote.snapshot","client":"client","view":"summary","request_id":"id","extra":0}"#,
        ),
    ] {
        assert_eq!(peer.request(credential, path, body).0, 400);
    }
    for (path, credential, body) in [
        ("/v1/ui/open", sender.as_str(), open("encoding")),
        ("/v1/ui/wait", client.as_str(), wait.to_owned()),
    ] {
        for headers in [
            "Content-Encoding: gzip\r\n",
            "Content-Encoding: identity\r\nContent-Encoding: gzip\r\n",
            "Content-Encoding: gzip\r\nContent-Encoding: identity\r\n",
            "Content-Encoding: identity, gzip\r\n",
            "Content-Encoding: identity\r\nContent-Encoding: identity\r\n",
        ] {
            assert_eq!(
                peer.response(peer.connect(credential, path, &body, headers))
                    .0,
                415
            );
        }
    }
    assert_eq!(
        peer.response(peer.connect(
            &sender,
            "/v1/ui/open",
            &open("identity"),
            "Content-Encoding: IDENTITY\r\n"
        ))
        .1,
        r#"{"status":"NO_CLIENT"}"#
    );
    let padded = format!(
        "{}{}",
        open("padded"),
        " ".repeat(1024 - open("padded").len())
    );
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &padded).1,
        r#"{"status":"NO_CLIENT"}"#
    );
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &format!("{padded} "))
            .0,
        413
    );
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", r#"{"runtime":"x"}"#).0,
        400
    );
    assert_eq!(
        peer.request(
            &client,
            "/v1/ui/wait",
            &wait.replace(r#""client":"client""#, r#""client":"other""#)
        )
        .0,
        401
    );
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &open("a")).1,
        r#"{"status":"NO_CLIENT"}"#
    );
    let waiting = peer.registered_wait(&client, wait);
    let other_wait = wait.replace(r#""client":"client""#, r#""client":"other""#);
    let other_waiting = peer.registered_wait(&other, &other_wait);
    let mut snapshot = TcpStream::connect_timeout(&peer.address, remaining(deadline)).unwrap();
    snapshot
        .set_write_timeout(Some(remaining(deadline)))
        .unwrap();
    write!(snapshot, "GET /v1/snapshot HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {read}\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(peer.response(snapshot).0, 200);
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &open("a")).1,
        r#"{"status":"DISPATCHED"}"#
    );
    let delivered = peer.response(waiting);
    assert_eq!(delivered.0, 200);
    assert_eq!(
        delivered.1,
        r#"{"status":"OPEN","runtime":"runtime","workspace":"remote.snapshot","client":"client","view":"indicators","request_id":"a"}"#
    );
    assert_eq!(peer.response(other_waiting).1, r#"{"status":"IDLE"}"#);
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &open("a")).1,
        r#"{"status":"DISPATCHED"}"#
    );
    assert_eq!(
        peer.request(
            &sender,
            "/v1/ui/open",
            &open("a").replace("indicators", "source")
        )
        .1,
        r#"{"status":"CONFLICT"}"#
    );
    let mut disconnected = peer.registered_wait(&client, wait);
    // EOF on the read half shows that the server observed the write-half close;
    // an ordinary wait timeout would instead return an IDLE response.
    disconnected.shutdown(Shutdown::Write).unwrap();
    disconnected
        .set_read_timeout(Some(remaining(deadline)))
        .unwrap();
    let mut byte = [0; 1];
    assert_eq!(
        disconnected.read(&mut byte).unwrap(),
        0,
        "server did not close the disconnected wait"
    );
    assert_eq!(
        peer.request(&sender, "/v1/ui/open", &open("b")).1,
        r#"{"status":"NO_CLIENT"}"#
    );
    let padded_wait = format!("{wait}{}", " ".repeat(1024 - wait.len()));
    assert_eq!(
        peer.request(&client, "/v1/ui/wait", &format!("{padded_wait} "))
            .0,
        413
    );
    assert_eq!(
        peer.request(&client, "/v1/ui/wait", &padded_wait).1,
        r#"{"status":"IDLE"}"#
    );
}

#[test]
fn daemon_rejects_partial_ui_configuration_without_exposing_tokens() {
    let deadline = Instant::now() + Duration::from_secs(20);
    let read = token("read");
    let store = std::env::temp_dir().join(format!("ui-route-{}.sqlite", token("store")));
    let mut process = Command::new(env!("CARGO_BIN_EXE_terminal-daemon"))
        .args(["--store", store.to_str().unwrap(), "--serve", "0"])
        .env("TERMINAL_READ_TOKEN", &read)
        .env("TERMINAL_UI_RUNTIME", "runtime")
        .env_remove("TERMINAL_UI_CLIENTS")
        .env_remove("TERMINAL_UI_OPEN_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = process.stdout.take().unwrap();
    let stderr = process.stderr.take().unwrap();
    let mut process = Guard(process, store);
    let drain = |mut pipe: Box<dyn Read + Send>| {
        let (send, receive) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut output = Vec::new();
            let result = pipe.read_to_end(&mut output).map(|_| output);
            let _ = send.send(result);
        });
        receive
    };
    let stdout = drain(Box::new(stdout));
    let stderr = drain(Box::new(stderr));
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        thread::sleep(remaining(deadline).min(Duration::from_millis(10)));
    };
    let stdout = stdout.recv_timeout(remaining(deadline)).unwrap().unwrap();
    let stderr = stderr.recv_timeout(remaining(deadline)).unwrap().unwrap();
    assert!(!status.success());
    assert!(String::from_utf8_lossy(&stderr).contains("incomplete UI route configuration"));
    assert!(!stdout
        .windows(read.len())
        .any(|part| part == read.as_bytes()));
    assert!(!stderr
        .windows(read.len())
        .any(|part| part == read.as_bytes()));
}
