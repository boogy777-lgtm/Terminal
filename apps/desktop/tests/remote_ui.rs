//! DSH-04. cargo test --manifest-path apps/desktop/Cargo.toml --locked --offline --test remote_ui
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};
use terminal_application::navigation::{Id, Open, View, WORKSPACE};
use terminal_desktop::remote::{Delivery, Failure, Reader, UiClient};
use terminal_protocol::navigation;

const RUNTIME: &str = "owner.1";
const CLIENT: &str = "native_desktop-1";

fn clients() -> (TcpListener, Reader, UiClient) {
    let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = format!("http://{}", server.local_addr().unwrap());
    let reader = Reader::new(&endpoint, "r".repeat(32)).unwrap();
    let ui = UiClient::new(&reader, RUNTIME.into(), CLIENT.into(), "u".repeat(32)).unwrap();
    (server, reader, ui)
}

fn accept_wait(server: &TcpListener) -> TcpStream {
    let (socket, _) = server.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut input = BufReader::new(&socket);
    let mut lines = input.by_ref().lines().map(Result::unwrap);
    assert_eq!(lines.next().unwrap(), "POST /v1/ui/wait HTTP/1.1");
    let mut bearer = 0;
    let mut json = 0;
    let mut length = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (name, value) = line.split_once(": ").unwrap();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => {
                assert!(
                    value
                        .strip_prefix("Bearer ")
                        .is_some_and(|v| v == "u".repeat(32))
                );
                bearer += 1;
            }
            "content-length" => {
                assert!(length.replace(value.parse::<usize>().unwrap()).is_none());
            }
            "content-type" => {
                assert_eq!(value, "application/json");
                json += 1;
            }
            "host" => assert_eq!(value, server.local_addr().unwrap().to_string()),
            "accept" => assert_eq!(value, "application/json"),
            "connection" => assert_eq!(value, "close"),
            _ => panic!("unexpected request header"),
        }
    }
    assert_eq!((bearer, json), (1, 1));
    let mut body = vec![0; length.unwrap()];
    input.read_exact(&mut body).unwrap();
    let wait = navigation::wait(&body).unwrap();
    assert_eq!(wait.runtime.as_str(), RUNTIME);
    assert_eq!(wait.workspace.as_str(), WORKSPACE);
    assert_eq!(wait.client.as_str(), CLIENT);
    socket
}

fn reply(status: &str, body: &[u8]) -> Result<Delivery, Failure> {
    let (server, _, ui) = clients();
    let waiter = ui.waiter();
    let call = thread::spawn(move || waiter.wait());
    let mut socket = accept_wait(&server);
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    socket.write_all(&response).unwrap();
    call.join().unwrap()
}

fn open(view: View) -> Open {
    let id = |s: &str| Id::new(s.to_owned()).unwrap();
    Open {
        runtime: id(RUNTIME),
        workspace: id(WORKSPACE),
        client: id(CLIENT),
        view,
        request_id: id("nav.001"),
    }
}

#[test]
fn address_and_bearer_are_distinct_and_bounded() {
    let (_, reader, _) = clients();
    for bad in ["", "-bad", "_id", "a/b", "a b", "é", &"x".repeat(65)] {
        for (runtime, client) in [(bad, CLIENT), (RUNTIME, bad)] {
            assert!(matches!(
                UiClient::new(&reader, runtime.into(), client.into(), "u".repeat(32)),
                Err(Failure::UiConfig)
            ));
        }
    }
    for token in [
        "r".repeat(32),
        "u".repeat(31),
        "u".repeat(129),
        " ".repeat(32),
        "\r\n".repeat(16),
    ] {
        assert!(matches!(
            UiClient::new(&reader, RUNTIME.into(), CLIENT.into(), token),
            Err(Failure::UiConfig)
        ));
    }
    assert!(UiClient::new(&reader, "9".repeat(64), CLIENT.into(), "!".repeat(128)).is_ok());
}

#[test]
fn accepts_only_a_scoped_post_and_exact_protocol_deliveries() {
    assert_eq!(
        reply("200 OK", &navigation::status("IDLE")),
        Ok(Delivery::Idle)
    );
    assert_eq!(
        reply("200 OK", &navigation::status("BUSY")),
        Ok(Delivery::Busy)
    );
    for view in [View::Summary, View::Indicators, View::Source] {
        let command = open(view);
        assert_eq!(
            reply("200 OK", &navigation::delivery(&command)),
            Ok(Delivery::Open {
                view,
                request_id: command.request_id
            })
        );
    }
}

#[test]
fn rejects_misdirected_incomplete_or_ambiguous_commands() {
    let body = navigation::delivery(&open(View::Indicators));
    for (field, invalid) in [
        ("runtime", "owner.2"),
        ("workspace", "other"),
        ("client", "other"),
        ("view", "Indicators"),
        ("view", "orders"),
        ("request_id", ""),
        ("request_id", "a/b"),
        ("request_id", &"u".repeat(32)),
        ("extra", "ignored"),
    ] {
        let mut altered: serde_json::Value = serde_json::from_slice(&body).unwrap();
        altered[field] = invalid.into();
        assert_eq!(
            reply("200 OK", &serde_json::to_vec(&altered).unwrap()),
            Err(Failure::Protocol)
        );
    }
    for invalid in [
        r#"{"status":"IDLE","client":"other"}"#,
        r#"{"status":"BUSY","request_id":"x"}"#,
        r#"{"status":"IDLE","status":"IDLE"}"#,
        r#"{"status":"OPEN","view":"source"}"#,
        r#"{"status":"UNKNOWN"}"#,
        r#"{"status":"IDLE"}{}"#,
        "null",
    ] {
        assert_eq!(reply("200 OK", invalid.as_bytes()), Err(Failure::Protocol));
    }
    assert_eq!(
        reply("307 Temporary Redirect\r\nLocation: /v1/snapshot", &body),
        Err(Failure::Http)
    );
    assert_eq!(reply("200 OK", &[b' '; 4097]), Err(Failure::Limit));
}

#[test]
fn dropping_the_owner_interrupts_a_live_wait_independent_of_snapshot_reads() {
    let (server, reader, ui) = clients();
    let waiter = ui.waiter();
    let active = waiter.clone();
    let call = thread::spawn(move || active.wait());
    let mut socket = accept_wait(&server);
    let snapshot = thread::spawn(move || reader.fetch());
    let (mut second, _) = server.accept().unwrap();
    let mut lines = BufReader::new(&second).lines().map(Result::unwrap);
    assert_eq!(lines.next().unwrap(), "GET /v1/snapshot HTTP/1.1");
    assert_eq!(
        lines
            .take_while(|l| !l.is_empty())
            .filter(|l| l.starts_with("Authorization:"))
            .inspect(|l| assert!(l == &format!("Authorization: Bearer {}", "r".repeat(32))))
            .count(),
        1
    );
    second
        .write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    assert_eq!(snapshot.join().unwrap().err(), Some(Failure::Unavailable));
    let started = Instant::now();
    drop(ui);
    assert_eq!(call.join().unwrap(), Err(Failure::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(waiter.wait(), Err(Failure::Cancelled));
    match socket.read(&mut [0]) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        _ => panic!("wait socket still open"),
    }
}

#[test]
fn fragmented_reply_cannot_renew_the_three_second_deadline() {
    let (server, _, ui) = clients();
    let waiter = ui.waiter();
    let started = Instant::now();
    let call = thread::spawn(move || waiter.wait());
    let mut socket = accept_wait(&server);
    socket.write_all(b"HTTP/1.1 200 OK\r\n").unwrap();
    thread::sleep(Duration::from_secs(2));
    socket
        .write_all(b"Content-Type: application/json\r\n")
        .unwrap();
    assert_eq!(call.join().unwrap(), Err(Failure::Offline));
    assert!((Duration::from_millis(2800)..Duration::from_secs(4)).contains(&started.elapsed()));
}
