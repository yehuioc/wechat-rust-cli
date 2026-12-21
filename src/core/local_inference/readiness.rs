//! Startup probes contain no chats. Check the listener again after connecting,
//! before putting the one-time key on the socket.
use super::{ALIAS, Budget, Server, assets::MODEL, failure};
use crate::domain::Result;
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    thread,
    time::Duration,
};

fn probe(server: &Server, budget: &Budget<'_>, route: &str, auth: bool) -> Result<(u16, Vec<u8>)> {
    budget.check()?;
    let invalid = || failure("E_MODEL_LOCAL_IDENTITY");
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
    let interval = Duration::from_millis(450);
    let mut stream = TcpStream::connect_timeout(&target, interval).map_err(|_| invalid())?;
    stream
        .set_write_timeout(Some(interval))
        .map_err(|_| invalid())?;
    stream
        .set_read_timeout(Some(interval))
        .map_err(|_| invalid())?;
    if !server.process.listening(server.port)? {
        return Err(invalid());
    }
    let mut request = format!(
        "{route} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: 0\r\n",
        server.port
    );
    if auth {
        request.push_str("Authorization: Bearer ");
        request.push_str(&server.key);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|_| invalid())?;
    let mut response = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        budget.check()?;
        let n = stream.read(&mut buffer).map_err(|_| invalid())?;
        if n == 0 {
            break;
        }
        if response.len() + n > 512 * 1024 {
            return Err(invalid());
        }
        response.extend_from_slice(&buffer[..n]);
    }
    let split = response
        .windows(4)
        .position(|s| s == b"\r\n\r\n")
        .ok_or_else(invalid)?;
    let code = std::str::from_utf8(&response[..split])
        .ok()
        .and_then(|header| {
            header
                .lines()
                .next()?
                .split_ascii_whitespace()
                .nth(1)?
                .parse::<u16>()
                .ok()
        })
        .ok_or_else(invalid)?;
    Ok((code, response.split_off(split + 4)))
}

fn model_matches(models: &Value, props: &Value) -> bool {
    let rows = models["data"].as_array();
    rows.is_some_and(|r| r.len() == 1 && r[0]["id"] == ALIAS)
        && props["model_path"]
            .as_str()
            .and_then(|s| Path::new(s).file_name())
            .is_some_and(|name| name == MODEL)
        && props["modalities"]["vision"] == true
}

pub(super) fn wait(server: &Server, budget: &Budget<'_>) -> Result<()> {
    loop {
        budget.check()?;
        if server.process.listening(server.port)? {
            match probe(server, budget, "GET /health", false)? {
                (200, _) => break,
                (503, _) => {}
                _ => return Err(failure("E_MODEL_LOCAL_IDENTITY")),
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    // Prove that an unauthenticated request cannot use the inference endpoint.
    if probe(server, budget, "POST /v1/chat/completions", false)?.0 != 401 {
        return Err(failure("E_MODEL_LOCAL_AUTH"));
    }
    let get = |path| {
        let (code, bytes) = probe(server, budget, path, true)?;
        if code != 200 {
            return Err(failure("E_MODEL_LOCAL_AUTH"));
        }
        serde_json::from_slice::<Value>(&bytes).map_err(|_| failure("E_MODEL_LOCAL_IDENTITY"))
    };
    let models = get("GET /v1/models")?;
    let props = get("GET /props")?;
    if !model_matches(&models, &props) {
        return Err(failure("E_MODEL_LOCAL_IDENTITY"));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn evidence_must_identify_the_pinned_model_and_vision_support() {
    let mut props = serde_json::json!({"model_path":MODEL,"modalities":{"vision":true}});
    let models = serde_json::json!({"data":[{"id":ALIAS}]});
    assert!(model_matches(&models, &props));
    assert!(!model_matches(
        &serde_json::json!({"data":[{"id":"unknown"}]}),
        &props
    ));
    props["model_path"] = "other.gguf".into();
    assert!(!model_matches(&models, &props));
    props["model_path"] = MODEL.into();
    props["modalities"]["vision"] = false.into();
    assert!(!model_matches(&models, &props));
}
