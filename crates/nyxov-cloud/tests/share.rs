#![cfg(unix)]
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nyxov_cloud::CloudError;

/// A one-shot fake link host on 127.0.0.1. It takes one request, answers
/// `reply` and returns the request bytes.
fn fake_host(status: u16, reply: &'static str) -> (String, std::thread::JoinHandle<Vec<u8>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api.php", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let n = conn.read(&mut buf).unwrap();
            req.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&req).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text
                    .to_lowercase()
                    .split("content-length: ")
                    .nth(1)
                    .and_then(|r| r.split("\r\n").next()?.parse::<usize>().ok())
                    .unwrap_or(0);
                if req.len() >= end + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        let _ = write!(
            conn,
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        req
    });
    (url, handle)
}

#[test]
fn share_posts_multipart_and_returns_the_link() {
    use nyxov_cloud::{Expiry, ShareHost, ShareHosts};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    fs::write(&file, b"VIDEOBYTES").unwrap();
    let (url, server) = fake_host(200, "https://litter.catbox.moe/ab12.mp4\n");
    let hosts = ShareHosts {
        litterbox: url,
        ..Default::default()
    };
    let mut last = None;
    let link = nyxov_cloud::share(
        &hosts,
        ShareHost::Litterbox(Expiry::Hour1),
        None,
        &file,
        &mut |p| last = Some(p),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(link, "https://litter.catbox.moe/ab12.mp4");
    let last = last.unwrap();
    assert_eq!((last.bytes, last.percent()), (10, 100));
    let req = String::from_utf8(server.join().unwrap()).unwrap();
    assert!(req.starts_with("POST /api.php"));
    assert!(req.contains("multipart/form-data; boundary="));
    assert!(req.contains("name=\"time\"\r\n\r\n1h\r\n"));
    assert!(req.contains("name=\"fileToUpload\"; filename=\"clip.mp4\""));
    assert!(req.contains("\r\n\r\nVIDEOBYTES\r\n--"));
}

#[test]
fn share_to_gofile_posts_the_file_field_and_reads_json() {
    use nyxov_cloud::{ShareHost, ShareHosts};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.webm");
    fs::write(&file, b"VIDEOBYTES").unwrap();
    let (url, server) = fake_host(
        200,
        r#"{"status":"ok","data":{"downloadPage":"https://gofile.io/d/Ab12Cd34"}}"#,
    );
    let hosts = ShareHosts {
        gofile: url,
        ..Default::default()
    };
    let link = nyxov_cloud::share(
        &hosts,
        ShareHost::Gofile,
        None,
        &file,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(link, "https://gofile.io/d/Ab12Cd34");
    let req = String::from_utf8(server.join().unwrap()).unwrap();
    assert!(req.starts_with("POST /api.php"));
    assert!(req.contains("name=\"file\"; filename=\"clip.webm\""));
    assert!(!req.contains("reqtype"));
    assert!(req.contains("\r\n\r\nVIDEOBYTES\r\n--"));
}

#[test]
fn share_reports_a_host_refusal_and_a_cancel() {
    use nyxov_cloud::{ShareHost, ShareHosts};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    fs::write(&file, b"x").unwrap();
    let (url, server) = fake_host(412, "No file");
    let hosts = ShareHosts {
        catbox: url,
        ..Default::default()
    };
    let err = nyxov_cloud::share(
        &hosts,
        ShareHost::Catbox,
        None,
        &file,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    server.join().unwrap();
    assert!(err.to_string().contains("HTTP 412"), "{err}");
    // A cancel before the body ends the call with `Cancelled`.
    let (url, _server) = fake_host(200, "https://x.y/a");
    let hosts = ShareHosts {
        catbox: url,
        ..Default::default()
    };
    let err = nyxov_cloud::share(
        &hosts,
        ShareHost::Catbox,
        None,
        &file,
        &mut |_| {},
        &AtomicBool::new(true),
    )
    .unwrap_err();
    assert!(matches!(err, CloudError::Cancelled));
}

#[test]
fn a_cancel_ends_an_upload_to_a_host_that_stopped_reading() {
    use nyxov_cloud::{ShareHost, ShareHosts};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    // More than the socket buffers of both ends hold.
    fs::File::create(&file).unwrap().set_len(100 << 20).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hosts = ShareHosts {
        catbox: format!("http://{}/api.php", listener.local_addr().unwrap()),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    std::thread::scope(|s| {
        let canceller = s.spawn(|| {
            let (conn, _) = listener.accept().unwrap();
            // Nobody reads; by now the write blocks.
            std::thread::sleep(Duration::from_secs(1));
            cancel.store(true, Ordering::Relaxed);
            (conn, Instant::now())
        });
        let mut sent = 0;
        let err = nyxov_cloud::share(
            &hosts,
            ShareHost::Catbox,
            None,
            &file,
            &mut |p| sent = p.bytes,
            &cancel,
        )
        .unwrap_err();
        let (_conn, at) = canceller.join().unwrap();
        assert!(matches!(err, CloudError::Cancelled), "{err}");
        assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
        assert!(
            (1..100 << 20).contains(&sent),
            "{sent} bytes: never blocked"
        );
    });
}

/// Manual check against the real hosts: `NYXOV_SHARE_FILE=<file> cargo test
/// -p nyxov-cloud --test share share_real -- --ignored --nocapture`.
#[test]
#[ignore = "uses the network"]
fn share_real_hosts() {
    use nyxov_cloud::{Expiry, ShareHost, ShareHosts};
    let file = std::env::var("NYXOV_SHARE_FILE").expect("set NYXOV_SHARE_FILE");
    for host in [
        ShareHost::Litterbox(Expiry::Hour1),
        ShareHost::Pomf,
        ShareHost::Quax,
        ShareHost::Tmpfiles,
    ] {
        let link = nyxov_cloud::share(
            &ShareHosts::default(),
            host,
            None,
            Path::new(&file),
            &mut |_| {},
            &AtomicBool::new(false),
        );
        println!("{}: {link:?}", host.name());
    }
}

#[test]
fn share_rejects_redirects_and_directories() {
    use nyxov_cloud::{ShareHost, ShareHosts};
    let dir = tempfile::tempdir().unwrap();
    let err = nyxov_cloud::share(
        &ShareHosts::default(),
        ShareHost::Catbox,
        None,
        dir.path(),
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(err.to_string().contains("regular files"), "{err}");

    let file = dir.path().join("clip.mp4");
    fs::write(&file, b"x").unwrap();
    let (url, server) = fake_host(302, "https://evil.example/a");
    let hosts = ShareHosts {
        catbox: url,
        ..Default::default()
    };
    let err = nyxov_cloud::share(
        &hosts,
        ShareHost::Catbox,
        None,
        &file,
        &mut |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    server.join().unwrap();
    assert!(err.to_string().contains("HTTP 302"), "{err}");
}

#[test]
fn streamable_gets_the_account_and_gives_a_link() {
    use nyxov_cloud::{Login, ShareHost, ShareHosts, check_login};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    fs::write(&file, b"VIDEOBYTES").unwrap();
    let login = Login {
        user: "me@example.com".into(),
        password: "pass".into(),
    };
    let share = |url: String, login: Option<&Login>| {
        let hosts = ShareHosts {
            streamable: url,
            ..Default::default()
        };
        let stop = AtomicBool::new(false);
        nyxov_cloud::share(
            &hosts,
            ShareHost::Streamable,
            login,
            &file,
            &mut |_| {},
            &stop,
        )
    };
    let (url, server) = fake_host(200, r#"{"shortcode": "abc12", "status": 1}"#);
    assert_eq!(
        share(url, Some(&login)).unwrap(),
        "https://streamable.com/abc12"
    );
    let req = String::from_utf8(server.join().unwrap()).unwrap();
    // `me@example.com:pass`
    let auth = "authorization: Basic bWVAZXhhbXBsZS5jb206cGFzcw==\r\n";
    assert!(req.to_lowercase().contains(&auth.to_lowercase()), "{req}");
    assert!(req.contains(auth.split(' ').next_back().unwrap()), "{req}");
    assert!(req.contains("name=\"file\"; filename=\"clip.mp4\""));

    let (url, server) = fake_host(401, "You must authenticate");
    let err = share(url, Some(&login)).unwrap_err().to_string();
    assert!(err.contains("does not accept the account"), "{err}");
    assert!(!err.contains("pass") && !format!("{login:?}").contains("pass"));
    server.join().unwrap();
    assert!(share("http://127.0.0.1:9/".into(), None).is_err());

    for (status, good) in [(401, false), (400, true)] {
        let (url, server) = fake_host(status, "x");
        let hosts = ShareHosts {
            streamable: url,
            ..Default::default()
        };
        assert_eq!(check_login(&hosts, &login).unwrap(), good, "{status}");
        server.join().unwrap();
    }
}
