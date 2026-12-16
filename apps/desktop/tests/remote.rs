//! P0 DSH-06 / AT-29 desktop read guard, round 8. Rust 1.100.1, Cargo.lock.
//! cargo test --manifest-path apps/desktop/Cargo.toml --locked --test remote
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};
use terminal_application::snapshot::{Binding, Quality, Snapshot};
use terminal_desktop::remote::{Failure, Monitor, Publication, Reader, Resync};

fn sample(seq: u64, revision: u64) -> Snapshot {
    Snapshot {
        binding: Binding {
            namespace: "demo".into(),
            instance: "native".into(),
            instrument: "TEST".into(),
            series: "fixture:проверка".into(),
            timeframe: "d1".into(),
        },
        seq,
        config_revision: revision,
        as_of: "2024-09-16".into(),
        available_at: 1_726_531_200,
        quality: Quality::Demo,
        close: 9_007_199_254_740_993,
        ema: vec![(9, Some(12345.25)), (200, None)],
        atr: None,
        rsi: Some(53.01),
    }
}

fn publish(snapshot: &Snapshot) -> Result<Publication, Failure> {
    Publication::decode(&terminal_protocol::encode(snapshot).unwrap())
}

#[test]
fn accepts_only_canonical_ipv4_loopback_and_daemon_token_shape() {
    for bad in [
        "http://localhost:9000",
        "http://127.0.0.2:9000",
        "http://127.0.0.1:0",
        "http://127.0.0.1:65536",
        "http://127.0.0.1:+1",
        "http://127.0.0.1:080",
        concat!("http://", "127.0.0.1:80", "@other.invalid"),
        "http://127.0.0.1:80/v1/snapshot",
        "http://127.0.0.1:80?next=1",
        "https://127.0.0.1:80",
        "http://127.0.0.1:80\r\n",
    ] {
        assert!(matches!(
            Reader::new(bad, "x".repeat(32)),
            Err(Failure::Endpoint)
        ));
    }
    let url = "http://127.0.0.1:65535";
    for token in [
        "x".repeat(31),
        "x".repeat(129),
        " ".repeat(32),
        "\r\n".repeat(32),
    ] {
        assert!(matches!(Reader::new(url, token), Err(Failure::Token)));
    }
    assert!(Reader::new(url, "x".repeat(128)).is_ok());
}

fn serve(handler: impl FnOnce(TcpStream) + Send + 'static) -> (Reader, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let reader = Reader::new(&format!("http://{address}"), "x".repeat(32)).unwrap();
    let worker = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
        assert_eq!(lines.next().unwrap(), "GET /v1/snapshot HTTP/1.1");
        let mut credentials = 0;
        for line in lines.take_while(|line| !line.is_empty()) {
            if let Some(value) = line.strip_prefix("Authorization: Bearer ") {
                assert!(value == "x".repeat(32));
                credentials += 1;
            }
        }
        assert_eq!(credentials, 1);
        handler(socket);
    });
    (reader, worker)
}

#[test]
fn scoped_get_preserves_exact_id_counters_price_and_missing_observations() {
    let expected = sample(9_007_199_254_740_993, 12);
    let bytes = terminal_protocol::encode(&expected).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let (reader, worker) = serve(move |mut socket| {
        write!(
            socket,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            bytes.len()
        )
        .unwrap();
        socket.write_all(&bytes).unwrap();
    });
    let got = reader.fetch().unwrap();
    worker.join().unwrap();
    assert_eq!(got.id, wire["snapshot_id"].as_str().unwrap());
    assert_eq!(got.snapshot, expected);
}

#[test]
fn rejects_redirects_unscoped_or_ambiguous_responses_and_limits_size() {
    for (response, failure) in [
        ("302 Found\r\nLocation: http://127.0.0.1:1", Failure::Http),
        ("401 Unauthorized", Failure::Unauthorized),
        ("403 Forbidden", Failure::Unauthorized),
        ("503 Service Unavailable", Failure::Unavailable),
        ("200 OK\r\nContent-Length: 65537", Failure::Limit),
        ("200 OK\r\nTransfer-Encoding: chunked", Failure::Http),
        (
            "200 OK\r\nContent-Length: 2\r\nContent-Length: 2",
            Failure::Http,
        ),
        ("200 OK\r\nContent-Length: 2", Failure::Protocol),
    ] {
        let (reader, worker) = serve(move |mut socket| {
            write!(
                socket,
                "HTTP/1.1 {response}\r\nContent-Type: application/json\r\n\r\n{{}}"
            )
            .unwrap();
        });
        assert_eq!(reader.fetch().err(), Some(failure));
        worker.join().unwrap();
    }
}

#[test]
fn rejects_malformed_and_ambiguous_http_headers() {
    let responses: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\ncontent-length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2, 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: +2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999999999999\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\ncontent-type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: text/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\nContent-Encoding: identity\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nContent-Length : 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nBad(Name): x\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\n Content-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nX-Note: a\rb\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 200 OK\r\nX-Note: \xff\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
        b"HTTP/1.1 2000 OK\r\nContent-Length: 2\r\nContent-Type: application/json\r\n\r\n{}",
    ];
    for &response in responses {
        let (reader, worker) = serve(move |mut socket| {
            let _ = socket.write_all(response);
        });
        assert_eq!(reader.fetch().err(), Some(Failure::Http), "{response:?}");
        worker.join().unwrap();
    }
}

#[test]
fn accepts_fragmented_crlf_headers_and_json_media_type_parameters() {
    let expected = sample(42, 3);
    let bytes = terminal_protocol::encode(&expected).unwrap();
    let (reader, worker) = serve(move |mut socket| {
        let header = format!(
            "HTTP/1.0 200 OK\r\nCONTENT-TYPE: Application/JSON; charset=utf-8\r\nCONTENT-LENGTH: {}\r\n\r\n",
            bytes.len()
        );
        for byte in header.bytes() {
            socket.write_all(&[byte]).unwrap();
        }
        socket.write_all(&bytes).unwrap();
    });
    assert_eq!(reader.fetch().unwrap().snapshot, expected);
    worker.join().unwrap();
}

#[test]
fn rejects_oversized_header_frame() {
    let (reader, worker) = serve(move |mut socket| {
        let _ = socket
            .write_all(format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "a".repeat(8192)).as_bytes());
    });
    assert_eq!(reader.fetch().err(), Some(Failure::Limit));
    worker.join().unwrap();
}

#[test]
fn cancellation_interrupts_a_stalled_socket_and_prevents_reopening() {
    let (tx, rx) = mpsc::channel();
    let (reader, worker) = serve(move |mut socket| {
        tx.send(()).unwrap();
        // Shutdown can surface as either EOF or a reset, never a new request.
        match socket.read(&mut [0]) {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            _ => panic!("pending read was not cancelled"),
        }
    });
    let reader = Arc::new(reader);
    let request = reader.clone();
    let call = thread::spawn(move || request.fetch());
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    reader.cancel();
    assert_eq!(call.join().unwrap().err(), Some(Failure::Cancelled));
    worker.join().unwrap();
    assert_eq!(reader.fetch().err(), Some(Failure::Cancelled));
}

#[test]
fn full_replacements_detect_gaps_revisions_binding_changes_and_reconnect() {
    let mut monitor = Monitor::default();
    monitor.accept(publish(&sample(1, 1)));
    monitor.accept(publish(&sample(2, 1)));
    assert_eq!(monitor.resync, None);
    monitor.accept(Err(Failure::Offline));
    assert_eq!(monitor.error, Some(Failure::Offline));
    assert_eq!(monitor.last.as_ref().unwrap().snapshot.seq, 2);
    monitor.accept(publish(&sample(2, 1)));
    assert_eq!(monitor.error, None);
    assert_eq!(monitor.resync, Some(Resync::Reconnected));
    monitor.accept(publish(&sample(7, 1)));
    assert_eq!(monitor.resync, Some(Resync::Sequence));
    monitor.accept(publish(&sample(1, 2)));
    assert_eq!(monitor.resync, Some(Resync::Revision));
    let mut changed = sample(8, 3);
    changed.binding.instance = "second".into();
    monitor.accept(publish(&changed));
    assert_eq!(monitor.resync, Some(Resync::Binding));
    assert_eq!(monitor.last.as_ref().unwrap().snapshot, changed);
}

#[test]
fn invalid_id_or_conflicting_content_never_replaces_the_confirmed_publication() {
    let original = sample(7, 1);
    let mut monitor = Monitor::default();
    monitor.accept(publish(&original));
    let mut invalid: serde_json::Value =
        serde_json::from_slice(&terminal_protocol::encode(&original).unwrap()).unwrap();
    invalid["snapshot_id"] = "different".into();
    monitor.accept(Publication::decode(&serde_json::to_vec(&invalid).unwrap()));
    assert_eq!(monitor.error, Some(Failure::Protocol));
    let mut conflicting = original.clone();
    conflicting.close += 1;
    monitor.accept(publish(&conflicting));
    assert_eq!(monitor.error, Some(Failure::Protocol));
    assert_eq!(monitor.last.as_ref().unwrap().snapshot, original);
}
