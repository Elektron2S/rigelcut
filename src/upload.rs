//! Upload a file to FluidNC's SD card over WiFi (WebUI `POST /upload`).
//!
//! The handler takes the target directory from the `path` form field, the
//! file name from the multipart part's filename (a leading `/` makes it
//! absolute), and the expected size from a field named `<fullname>S`; the
//! firmware deletes the file if the received size does not match.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

pub fn sd_upload(host: &str, http_port: u16, name: &str, data: &[u8], progress: &dyn Fn(usize, usize)) -> Result<String> {
    let full = if name.starts_with('/') { name.to_string() } else { format!("/{name}") };
    let boundary = format!("----RigelCut{:016x}", data.len() as u64 ^ 0x5eed_f1d0_b0a7);
    let mut head = String::new();
    head += &format!("--{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n/\r\n");
    head += &format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{full}S\"\r\n\r\n{}\r\n", data.len());
    head += &format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"myfile[]\"; filename=\"{full}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!("\r\n--{boundary}--\r\n");
    let body_len = head.len() + data.len() + tail.len();

    let addr = (host, http_port)
        .to_socket_addrs()
        .with_context(|| format!("resolving {host}"))?
        .next()
        .ok_or_else(|| anyhow!("no address for {host}"))?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).with_context(|| format!("connecting to {addr}"))?;
    s.set_write_timeout(Some(Duration::from_secs(30)))?;
    s.set_read_timeout(Some(Duration::from_secs(60)))?;
    let req = format!(
        "POST /upload HTTP/1.1\r\nHost: {host}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes())?;
    s.write_all(head.as_bytes())?;
    let mut sent = 0;
    for chunk in data.chunks(8192) {
        s.write_all(chunk).context("upload interrupted")?;
        sent += chunk.len();
        progress(sent, data.len());
    }
    s.write_all(tail.as_bytes())?;
    s.flush()?;

    let mut r = BufReader::new(s);
    // Read raw bytes and decode lossily: a reply that is not valid UTF-8 must still
    // produce a readable error rather than an empty (and so "successful") body.
    let mut status = Vec::new();
    r.read_until(b'\n', &mut status).context("no HTTP response")?;
    let status = String::from_utf8_lossy(&status);
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut body = Vec::new();
    let _ = r.read_to_end(&mut body);
    let body = String::from_utf8_lossy(&body).into_owned();
    let body = body.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or(body);
    if code != 200 {
        bail!("upload failed: HTTP {code} {}", body.trim());
    }
    // WebUI returns a JSON listing with a "status" field.
    let st = serde_json::from_str::<serde_json::Value>(body.trim())
        .ok()
        .and_then(|v| v.get("status").and_then(|s| s.as_str()).map(str::to_string))
        .unwrap_or_default();
    let low = st.to_ascii_lowercase();
    if low.contains("fail") || low.contains("error") || low.contains("mismatch") || low.contains("no sd") || low.contains("not enough") {
        bail!("upload failed: {st}");
    }
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn multipart_shape() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if let Some(v) = line.strip_prefix("Content-Length: ") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let mut s = s;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"files\":[],\"path\":\"/\",\"status\":\"Ok\"}").unwrap();
            String::from_utf8(body).unwrap()
        });
        let out = sd_upload("127.0.0.1", port, "job.gcode", b"G0 X1\nG1 X2 S10\n", &|_, _| {}).unwrap();
        assert_eq!(out, "/job.gcode");
        let body = h.join().unwrap();
        assert!(body.contains("name=\"path\"\r\n\r\n/\r\n"));
        assert!(body.contains("name=\"/job.gcodeS\"\r\n\r\n16\r\n"));
        assert!(body.contains("filename=\"/job.gcode\""));
        assert!(body.contains("G0 X1\nG1 X2 S10\n\r\n--"));
    }

    /// Accept one upload and answer with `reply`.
    fn reply_server(reply: &'static [u8]) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
            let mut buf = [0u8; 4096];
            while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
            let _ = s.write_all(reply);
        });
        port
    }

    #[test]
    fn malformed_http_replies_are_errors_not_panics() {
        let cases: &[(&[u8], bool)] = &[
            (b"HTTP/1.1 200 OK\r\n\r\n{\"status\":\"\xff upload failed\"}", false),
            (b"\xff\xfe garbage\r\n\r\n\xff", false),
            (b"HTTP/1.1 500\r\n\r\n\xc3(", false),
            (b"HTTP/1.1", false),
            (b"", false),
            (b"HTTP/1.1 200 OK\r\n\r\nnot json \xff", true),
        ];
        for (reply, ok) in cases {
            let port = reply_server(reply);
            let r = sd_upload("127.0.0.1", port, "j.gcode", b"G0 X1\n", &|_, _| {});
            assert_eq!(r.is_ok(), *ok, "{:?} -> {r:?}", String::from_utf8_lossy(reply));
        }
    }
}
