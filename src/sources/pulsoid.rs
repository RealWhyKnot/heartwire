use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tungstenite::Message;

use super::{Context, Wake};
use crate::heart_rate;

const RPC_URL: &str = "https://api.stromno.com/v1/api/public/rpc";
const RETRY: Duration = Duration::from_secs(5);
const SILENCE: Duration = Duration::from_secs(90);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn run(ctx: &Context, widget: &str) {
    if widget.is_empty() {
        ctx.status("Set a Pulsoid widget ID in Settings");
        while !ctx.sleep(Duration::from_secs(3600)) {}
        return;
    }
    while !ctx.stopped() {
        match socket_url(widget) {
            Ok(url) => listen(ctx, &url),
            Err(error) => {
                let _ = crate::log::write_changed(&format!("pulsoid widget lookup: {error}"));
                ctx.status("Pulsoid widget not found, retrying");
            }
        }
        ctx.sleep(RETRY);
    }
}

fn socket_url(widget: &str) -> Result<String, String> {
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
        .to_string();
    let body = serde_json::json!({
        "id": id,
        "jsonrpc": "2.0",
        "method": "getWidget",
        "params": { "widgetId": widget },
    });
    let text = crate::net::agent(Duration::from_secs(15))
        .post(RPC_URL)
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|err| format!("look up the Pulsoid widget on api.stromno.com: {err}"))?
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("read the Pulsoid widget reply from api.stromno.com: {err}"))?;
    ramiel_url(&text)
}

pub(crate) fn ramiel_url(reply: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(reply)
        .map_err(|err| format!("parse the Pulsoid widget reply: {err}"))?;
    if let Some(error) = value.get("error") {
        return Err(error.to_string());
    }
    let url = value["result"]["ramielUrl"]
        .as_str()
        .ok_or_else(|| "reply has no socket address".to_string())?;
    if !allowed_socket(url) {
        return Err(
            "the widget reply pointed to a socket that isn't a secure Pulsoid or Stromno address"
                .into(),
        );
    }
    Ok(url.to_owned())
}

const SOCKET_DOMAINS: [&str; 2] = ["pulsoid.net", "stromno.com"];

fn allowed_socket(url: &str) -> bool {
    let Ok(uri) = tungstenite::http::Uri::try_from(url) else {
        return false;
    };
    if !uri
        .scheme_str()
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("wss"))
    {
        return false;
    }
    uri.host().is_some_and(|host| {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        SOCKET_DOMAINS.iter().any(|domain| on_domain(&host, domain))
    })
}

fn on_domain(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    let Some(prefix) = host
        .strip_suffix(domain)
        .and_then(|rest| rest.strip_suffix('.'))
    else {
        return false;
    };
    !prefix.is_empty()
        && !prefix.starts_with('.')
        && !prefix.ends_with('.')
        && !prefix.contains("..")
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
}

pub(crate) fn bpm_from_message(message: &str) -> Option<u16> {
    let value: Value = serde_json::from_str(message).ok()?;
    let rate = &value["data"]["heartRate"];
    let bpm = rate
        .as_f64()
        .or_else(|| rate.as_str()?.trim().parse().ok())?;
    heart_rate::bpm_from_f64(bpm)
}

fn connect(ctx: &Context, host: &str, port: u16) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
    for addr in (host, port).to_socket_addrs()? {
        if ctx.stopped() {
            break;
        }
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(tcp) => return Ok(tcp),
            Err(error) => last = error,
        }
    }
    Err(last)
}

struct WakeGuard<'ctx>(&'ctx Context);

impl Drop for WakeGuard<'_> {
    fn drop(&mut self) {
        self.0.set_wake(Wake::None);
    }
}

fn listen(ctx: &Context, url: &str) {
    let Ok(request) = tungstenite::client::IntoClientRequest::into_client_request(url) else {
        ctx.status("Pulsoid sent a bad socket address");
        return;
    };
    let host = request.uri().host().unwrap_or_default().to_owned();
    let port = request.uri().port_u16().unwrap_or(443);
    let tcp = match connect(ctx, &host, port) {
        Ok(tcp) => tcp,
        Err(error) => {
            if !ctx.stopped() {
                tracing::warn!(error = %error, "pulsoid connect: {error}");
                ctx.status("Can't reach Pulsoid, retrying");
            }
            return;
        }
    };
    let _ = tcp.set_read_timeout(Some(SILENCE));
    let wake_guard = tcp.try_clone().ok().map(|clone| {
        ctx.set_wake(Wake::Shutdown(clone));
        WakeGuard(ctx)
    });
    let mut socket = match tungstenite::client_tls(request, tcp) {
        Ok((socket, _)) => socket,
        Err(error) => {
            tracing::warn!(error = %error, "pulsoid handshake: {error}");
            ctx.status("Can't reach Pulsoid, retrying");
            return;
        }
    };
    ctx.status("Pulsoid connected");
    tracing::info!("pulsoid connected");
    while !ctx.stopped() {
        match socket.read() {
            Ok(Message::Text(text)) => {
                if let Some(bpm) = bpm_from_message(&text) {
                    ctx.reading(bpm);
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(error) => {
                if !ctx.stopped() {
                    tracing::warn!(error = %error, "pulsoid socket: {error}");
                }
                break;
            }
        }
    }
    drop(wake_guard);
    if !ctx.stopped() {
        ctx.status("Pulsoid disconnected, retrying");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_reply() {
        let ok = r#"{"jsonrpc":"2.0","id":"1","result":{"ramielUrl":"wss://ramiel.pulsoid.net/listen/abc"}}"#;
        assert_eq!(
            ramiel_url(ok).unwrap(),
            "wss://ramiel.pulsoid.net/listen/abc"
        );
        let missing =
            r#"{"jsonrpc":"2.0","error":{"code":-33404,"message":"EntityNotFound"},"id":"1"}"#;
        assert!(ramiel_url(missing).is_err());
        assert!(ramiel_url(r#"{"result":{"ramielUrl":"http://x"}}"#).is_err());
        assert!(ramiel_url("<html>").is_err());
        assert_eq!(
            ramiel_url(r#"{"result":{"ramielUrl":"wss://dev.pulsoid.net/listen/widget"}}"#)
                .unwrap(),
            "wss://dev.pulsoid.net/listen/widget"
        );
        assert!(
            ramiel_url(r#"{"result":{"ramielUrl":"ws://ramiel.pulsoid.net/listen/abc"}}"#).is_err()
        );
        assert!(ramiel_url(r#"{"result":{"ramielUrl":"wss://evil.example/listen/abc"}}"#).is_err());
        assert!(
            ramiel_url(
                r#"{"result":{"ramielUrl":"wss://ramiel.pulsoid.net.evil.example/listen/abc"}}"#
            )
            .is_err()
        );
        assert!(
            ramiel_url(r#"{"result":{"ramielUrl":"wss://notpulsoid.net/listen/abc"}}"#).is_err()
        );
        assert!(ramiel_url(r#"{"result":{"ramielUrl":"wss://127.0.0.1/listen/abc"}}"#).is_err());
    }

    #[test]
    fn socket_hosts() {
        let allowed = [
            "wss://pulsoid.net/listen/abc",
            "wss://ramiel.pulsoid.net/listen/abc",
            "WSS://Ramiel.Pulsoid.NET./listen/abc",
            "wss://stromno.com/listen/abc",
            "wss://ramiel.stromno.com/listen/abc",
            "wss://dev.api.stromno.com:443/listen/abc",
        ];
        for url in allowed {
            assert!(allowed_socket(url), "{url}");
        }
        let rejected = [
            "ws://ramiel.stromno.com/listen/abc",
            "https://ramiel.stromno.com/listen/abc",
            "wss://notstromno.com/listen/abc",
            "wss://ramiel.stromno.com.evil.example/listen/abc",
            "wss://ramiel.pulsoid.net@evil.example/listen/abc",
            "wss://.stromno.com/listen/abc",
            "wss://a..stromno.com/listen/abc",
            "wss://evil.example/listen/abc",
            "wss:///listen/abc",
            "",
        ];
        for url in rejected {
            assert!(!allowed_socket(url), "{url}");
        }
        assert_eq!(
            ramiel_url(r#"{"result":{"ramielUrl":"wss://evil.example/x"}}"#).unwrap_err(),
            "the widget reply pointed to a socket that isn't a secure Pulsoid or Stromno address"
        );
    }

    #[test]
    fn socket_messages() {
        assert_eq!(
            bpm_from_message(r#"{"timestamp":1,"data":{"heartRate":72}}"#),
            Some(72)
        );
        assert_eq!(bpm_from_message(r#"{"data":{"heartRate":"81"}}"#), Some(81));
        assert_eq!(bpm_from_message(r#"{"data":{"heartRate":0}}"#), None);
        assert_eq!(bpm_from_message(r#"{"data":{}}"#), None);
        assert_eq!(bpm_from_message("ping"), None);
    }

    #[test]
    #[ignore = "talks to api.stromno.com"]
    fn unknown_widget_is_reported_by_the_real_service() {
        let error = socket_url("00000000-0000-0000-0000-000000000000").unwrap_err();
        assert!(error.contains("EntityNotFound"), "{error}");
    }
}
