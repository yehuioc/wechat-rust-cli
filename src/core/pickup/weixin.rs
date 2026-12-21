use super::Session;
use crate::{
    core::error,
    domain::{Diagnostic, Result},
};
use aes::{
    Aes128,
    cipher::{BlockEncrypt, KeyInit},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use reqwest::{Client, RequestBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};

const API: &str = "https://ilinkai.weixin.qq.com";
const CDN: &str = "https://novac2c.cdn.weixin.qq.com/c2c/upload";
const VERSION: &str = "2.4.8";
const REQUEST_LIMIT: usize = 2 * 1024 * 1024;
// Tencent's login client permits a 35-second long poll for QR status.
const QR_STATUS_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Deserialize, Serialize)]
pub(super) struct Account {
    token: String,
    pub ilink_bot_id: String,
    pub ilink_user_id: String,
    base: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Incoming {
    pub id: String,
    pub text: String,
    context: String,
    #[serde(default)]
    pub sequence: Option<String>,
}

impl Incoming {
    fn from_message(account: &Account, message: &Value, live_since_ms: i64) -> Option<Self> {
        // The poll cursor is a continuation token, not proof that a command
        // was created while this listener was running.
        let created = positive_id(&message["create_time_ms"])?.parse::<i64>().ok()?;
        if live_since_ms <= 0
            || message["message_type"].as_u64() != Some(1)
            || created < live_since_ms
            || created > crate::domain::now_ms()
            || account.ilink_user_id.trim().is_empty()
            || account.ilink_bot_id.trim().is_empty()
            || account.ilink_user_id == account.ilink_bot_id
            || message["from_user_id"].as_str() != Some(&account.ilink_user_id)
            || message["to_user_id"].as_str() != Some(&account.ilink_bot_id)
            || message.get("group_id").is_some_and(|id| id.as_str() != Some(""))
            || message.get("delete_time_ms").is_some_and(|time| {
                time.as_u64() != Some(0) && time.as_str() != Some("0")
            })
            || message["message_state"].as_u64() != Some(2)
            || message.get("client_id").is_some_and(|id| {
                id.as_str().is_none_or(|id| id.starts_with("archivecli-"))
            })
            || !message["ref_msg"].is_null()
            || message.get("run_id").is_some_and(|id| id.as_str() != Some(""))
        {
            return None;
        }
        let sequence = positive_id(&message["seq"]).map(|seq| format!("seq:{seq}"));
        let id = positive_id(&message["message_id"]).or_else(|| sequence.clone())?;
        let context = required(&message["context_token"])?;
        // Never splice a caption, quoted text or a tool result into a command.
        let [item] = message["item_list"].as_array()?.as_slice() else { return None };
        if item["type"].as_u64() != Some(1)
            || item.get("is_completed").is_some_and(|v| v.as_bool() != Some(true))
            || !item["ref_msg"].is_null()
            || item.as_object()?.keys().any(|key| key.ends_with("_item") && key != "text_item")
        {
            return None;
        }
        let text = required(&item["text_item"]["text"])?;
        if text.trim().is_empty() || text.contains('\0') || text.len() > 4096
            || context.trim().is_empty() || context.len() > 16384 {
            return None;
        }
        Some(Self {
            id,
            text: text.into(),
            context: context.into(),
            sequence,
        })
    }

    pub fn identities(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.id).chain(self.sequence.iter().filter(|seq| **seq != self.id))
    }

    pub fn client_id(&self, account: &Account) -> String {
        let id = hex(&Sha256::digest(format!("{}:{}", account.ilink_bot_id, self.id)));
        format!("archivecli-{}", &id[..32])
    }
}

fn positive_id(value: &Value) -> Option<String> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| *n != 0)
        .map(|n| n.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Submitted,
    Rejected,
    Unknown,
}

pub(super) fn failure(code: &str) -> Diagnostic {
    error(
        code,
        "weixin",
        "微信助手请求失败，未记录凭证、正文或服务端响应",
        "检查网络、微信绑定和 pickup status",
    )
}

fn required(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn weixin_url(value: &str) -> Result<Url> {
    let url = Url::parse(value).map_err(|_| failure("E_PICKUP_API_URL"))?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !url
            .host_str()
            .is_some_and(|host| host.ends_with(".weixin.qq.com"))
    {
        return Err(failure("E_PICKUP_API_URL"));
    }
    Ok(url)
}

fn api_url(value: &str) -> Result<Url> {
    let url = weixin_url(value)?;
    if url.path() != "/" || url.query().is_some() {
        return Err(failure("E_PICKUP_API_URL"));
    }
    Ok(url)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| failure("E_PICKUP_RANDOM"))?;
    Ok(bytes)
}

fn encrypt(mut clear: Vec<u8>, key: &[u8; 16]) -> Vec<u8> {
    let padding = 16 - clear.len() % 16;
    clear.resize(clear.len() + padding, padding as u8);
    let cipher = Aes128::new(key.into());
    for block in clear.chunks_exact_mut(16) {
        cipher.encrypt_block(block.into());
    }
    clear
}

pub(super) struct Weixin {
    client: Client,
    rt: tokio::runtime::Runtime,
}

struct BindingImage<'a>(&'a Path);

impl Drop for BindingImage<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0);
    }
}

impl Weixin {
    pub fn new() -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| failure("E_PICKUP_CLIENT"))?;
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| failure("E_PICKUP_CLIENT"))?;
        Ok(Self { client, rt })
    }

    fn app_headers(request: RequestBuilder) -> RequestBuilder {
        request
            .header("iLink-App-Id", "bot")
            .header("iLink-App-ClientVersion", "132104")
    }

    fn post(
        &self,
        base: &str,
        method: &str,
        token: Option<&str>,
        payload: &Value,
    ) -> Result<RequestBuilder> {
        let url = api_url(base)?
            .join(&format!("ilink/bot/{method}"))
            .map_err(|_| failure("E_PICKUP_API_URL"))?;
        let uin = u32::from_le_bytes(random()?).to_string();
        let request = Self::app_headers(self.client.post(url))
            .header("AuthorizationType", "ilink_bot_token")
            .header("X-WECHAT-UIN", STANDARD.encode(uin));
        Ok(match token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
        .json(payload))
    }

    async fn response_body(request: RequestBuilder, timeout: Duration) -> Result<Vec<u8>> {
        let network_error = |e: reqwest::Error| {
            failure(if e.is_timeout() { "E_PICKUP_TIMEOUT" } else { "E_PICKUP_NETWORK" })
        };
        let mut response = request.timeout(timeout).send().await.map_err(network_error)?;
        if !response.status().is_success() {
            return Err(failure("E_PICKUP_HTTP"));
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if chunk.len() > REQUEST_LIMIT - data.len() {
                return Err(failure("E_PICKUP_RESPONSE_LIMIT"));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    fn json(&self, request: RequestBuilder, timeout: Duration) -> Result<Value> {
        let data = self.rt.block_on(Self::response_body(request, timeout))?;
        serde_json::from_slice(&data).map_err(|_| failure("E_PICKUP_RESPONSE"))
    }

    pub fn bind(&self, qr_path: &Path) -> Result<Account> {
        let response = self.json(
            self.post(
                API,
                "get_bot_qrcode?bot_type=3",
                None,
                &json!({
                    "local_token_list": []
                }),
            )?,
            Duration::from_secs(15),
        )?;
        let code = required(&response["qrcode"]).ok_or_else(|| failure("E_PICKUP_QR"))?;
        let content =
            required(&response["qrcode_img_content"]).ok_or_else(|| failure("E_PICKUP_QR"))?;
        let qr =
            qrcode::QrCode::with_error_correction_level(content.as_bytes(), qrcode::EcLevel::L)
                .map_err(|_| failure("E_PICKUP_QR"))?;
        let width = qr.width();
        let pixels = ((width + 8) * 6) as u32;
        let colors = qr.to_colors();
        image::GrayImage::from_fn(pixels, pixels, |x, y| {
            let x = (x / 6) as i32 - 4;
            let y = (y / 6) as i32 - 4;
            let dark = x >= 0
                && y >= 0
                && x < width as i32
                && y < width as i32
                && colors[y as usize * width + x as usize] == qrcode::Color::Dark;
            image::Luma([if dark { 0 } else { 255 }])
        })
        .save(qr_path)
        .map_err(|_| failure("E_PICKUP_QR_FILE"))?;
        let _image = BindingImage(qr_path);
        println!("用本人微信扫描并确认：{}", qr_path.display());
        io::stdout().flush().map_err(crate::core::io_error)?;
        let started = Instant::now();
        let mut base = API.to_owned();
        let mut pin = String::new();
        let mut scanned = false;
        let mut reported_wait = false;
        let mut reported_timeout = false;
        while started.elapsed() < Duration::from_secs(240) {
            let mut url = api_url(&base)?
                .join("ilink/bot/get_qrcode_status")
                .map_err(|_| failure("E_PICKUP_API_URL"))?;
            url.query_pairs_mut().append_pair("qrcode", code);
            if !pin.is_empty() {
                url.query_pairs_mut().append_pair("verify_code", &pin);
            }
            let request = Self::app_headers(self.client.get(url));
            let poll_started = Instant::now();
            let v = match self.json(request, QR_STATUS_TIMEOUT) {
                Ok(v) => v,
                Err(d) if d.code == "E_PICKUP_TIMEOUT" => {
                    if !reported_timeout {
                        println!("本机等待微信响应超时（{} 秒），继续轮询。", QR_STATUS_TIMEOUT.as_secs());
                        reported_timeout = true;
                    }
                    continue;
                }
                Err(d) => return Err(d),
            };
            match v["status"].as_str() {
                Some("confirmed") => {
                    let get = |name| {
                        required(&v[name])
                            .map(str::to_owned)
                            .ok_or_else(|| failure("E_PICKUP_BIND_FIELDS"))
                    };
                    let base = get("baseurl")?;
                    api_url(&base)?;
                    return Ok(Account {
                        token: get("bot_token")?,
                        ilink_bot_id: get("ilink_bot_id")?,
                        ilink_user_id: get("ilink_user_id")?,
                        base,
                    });
                }
                Some("scaned_but_redirect") => {
                    if !scanned {
                        println!("微信已上报扫码，等待手机授权确认。");
                        scanned = true;
                    }
                    let host =
                        required(&v["redirect_host"]).ok_or_else(|| failure("E_PICKUP_API_URL"))?;
                    base = api_url(&format!("https://{host}"))?.to_string();
                }
                Some("scaned") => {
                    if !scanned {
                        println!("微信已上报扫码，等待手机授权确认。");
                        scanned = true;
                    }
                    pin.clear();
                }
                Some("expired") => return Err(if scanned {
                    error("E_PICKUP_QR_EXPIRED_AFTER_SCAN", "weixin_bind",
                        "微信已上报扫码，但在收到授权确认前二维码过期",
                        "核对手机端授权页面或错误提示")
                } else {
                    error("E_PICKUP_QR_EXPIRED", "weixin_bind",
                        "二维码已过期，微信未向本机上报扫码状态",
                        "核对手机扫一扫后显示的页面或错误提示")
                }),
                Some("verify_code_blocked") => return Err(failure("E_PICKUP_QR_PIN_BLOCKED")),
                Some("binded_redirect") => return Err(failure("E_PICKUP_QR_ALREADY_BOUND")),
                Some(status) if status.contains("need_verifycode") => {
                    scanned = true;
                    print!("输入手机上显示的验证码：");
                    io::stdout().flush().map_err(crate::core::io_error)?;
                    pin.clear();
                    io::stdin()
                        .read_line(&mut pin)
                        .map_err(crate::core::io_error)?;
                    pin = pin.trim().to_owned();
                    if !(4..=8).contains(&pin.len()) || !pin.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(failure("E_PICKUP_PIN"));
                    }
                }
                Some("wait") => {
                    if !reported_wait {
                        println!("微信返回等待状态（本次轮询 {:.1} 秒）。", poll_started.elapsed().as_secs_f64());
                        reported_wait = true;
                    }
                }
                _ => return Err(failure("E_PICKUP_QR_STATUS")),
            }
            std::thread::sleep(Duration::from_millis(350));
        }
        Err(failure("E_PICKUP_QR_TIMEOUT"))
    }

    pub fn receive(
        &self,
        account: &Account,
        state: &mut Session,
        live_since_ms: i64,
        interrupted: impl Fn() -> Result<bool>,
    ) -> Result<bool> {
        let request = self.post(
            &account.base,
            "getupdates",
            Some(&account.token),
            &json!({"get_updates_buf":state.cursor, "base_info": base_info()}),
        )?;
        let response = Self::response_body(request, Duration::from_secs(42));
        self.poll_updates(response, account, state, live_since_ms, interrupted)
    }

    fn poll_updates(
        &self,
        response: impl std::future::Future<Output = Result<Vec<u8>>>,
        account: &Account,
        state: &mut Session,
        live_since_ms: i64,
        interrupted: impl Fn() -> Result<bool>,
    ) -> Result<bool> {
        if interrupted()? {
            return Ok(false);
        }
        let Some(data) = self.rt.block_on(async {
            // Poll the *same* request, including the body. A tick must never
            // resubmit getupdates or reset its 42-second overall deadline.
            let mut poll = Box::pin(response);
            let result = loop {
                let tick = tokio::time::timeout(Duration::from_millis(250), poll.as_mut()).await;
                match interrupted() {
                    Ok(false) => {}
                    control => break control.map(|_| None),
                }
                if let Ok(response) = tick {
                    // Only the short control tick is retried. A real network
                    // timeout must reach the caller's backoff and status path.
                    break response.map(Some);
                }
            };
            // This runtime only drives I/O during block_on. Let the HTTP
            // connection task observe cancellation before parking.
            drop(poll);
            if !matches!(result, Ok(Some(_))) {
                tokio::task::yield_now().await;
            }
            result
        })? else {
            return Ok(false);
        };
        let v: Value = serde_json::from_slice(&data).map_err(|_| failure("E_PICKUP_RESPONSE"))?;
        if !v.is_object() || v.get("msgs").is_some_and(|msgs| !msgs.is_array())
            || v.get("get_updates_buf").is_some_and(|cursor| !cursor.is_string())
        {
            return Err(failure("E_PICKUP_RESPONSE"));
        }
        if rejected(&v) {
            return Err(failure("E_PICKUP_POLL_REJECTED"));
        }
        if interrupted()? {
            return Ok(false);
        }
        Ok(Self::queue(account, state, &v, live_since_ms))
    }

    fn queue(account: &Account, state: &mut Session, response: &Value, live_since_ms: i64) -> bool {
        if rejected(response)
            || (!state.bot.is_empty() && state.bot != account.ilink_bot_id)
            || (!state.owner.is_empty() && state.owner != account.ilink_user_id)
        {
            return false;
        }
        let mut changed = false;
        let mut ignored = 0;
        for msg in response["msgs"].as_array().into_iter().flatten() {
            let Some(incoming) = Incoming::from_message(account, msg, live_since_ms) else {
                ignored += 1;
                continue;
            };
            if !incoming.identities().any(|id| state.processed.contains(id)
                || state.in_flight.as_ref() == Some(id)
                || state.pending.iter().any(|m| m.identities().any(|known| known == id))) {
                state.pending.push_back(incoming);
                changed = true;
            }
        }
        if let Some(cursor) = required(&response["get_updates_buf"]).filter(|s| *s != state.cursor)
        {
            state.cursor = cursor.into();
            changed = true;
        }
        if changed {
            state.ignored = state.ignored.saturating_add(ignored);
        }
        changed
    }

    pub fn text(text: &str) -> Value {
        json!({"type":1,"text_item":{"text":text}})
    }

    pub fn upload(&self, account: &Account, name: &str, bytes: Vec<u8>) -> Result<Value> {
        let key = random::<16>()?;
        let key_hex = hex(&key);
        let file_key = hex(&random::<16>()?);
        let size = bytes.len();
        let checksum = hex(&Md5::digest(&bytes));
        let data = encrypt(bytes, &key);
        let v = self.json(
            self.post(
                &account.base,
                "getuploadurl",
                Some(&account.token),
                &json!({
                    "filekey":file_key,"media_type":3,"to_user_id":account.ilink_user_id,
                    "rawsize":size,"rawfilemd5":checksum,"filesize":data.len(),"no_need_thumb":true,
                    "aeskey":key_hex,"base_info":base_info()
                }),
            )?,
            Duration::from_secs(15),
        )?;
        if rejected(&v) {
            return Err(failure("E_PICKUP_UPLOAD_REJECTED"));
        }
        let url = if let Some(url) = required(&v["upload_full_url"]) {
            weixin_url(url)?
        } else {
            let param = required(&v["upload_param"]).ok_or_else(|| failure("E_PICKUP_CDN_URL"))?;
            let mut url = weixin_url(CDN)?;
            url.query_pairs_mut()
                .append_pair("encrypted_query_param", param)
                .append_pair("filekey", &file_key);
            url
        };
        let download_param = self.rt.block_on(async {
            let response = self
                .client
                .post(url)
                .timeout(Duration::from_secs(60))
                .header("Content-Type", "application/octet-stream")
                .body(data)
                .send()
                .await
                .map_err(|_| failure("E_PICKUP_CDN"))?;
            if response.status() != reqwest::StatusCode::OK {
                return Err(failure("E_PICKUP_CDN"));
            }
            response
                .headers()
                .get("x-encrypted-param")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| failure("E_PICKUP_CDN"))
        })?;
        Ok(
            json!({"type":4,"file_item":{"file_name":name,"len":size.to_string(),
            "media":{"encrypt_query_param":download_param,"aes_key":STANDARD.encode(key_hex),"encrypt_type":1}}}),
        )
    }

    fn payload(account: &Account, incoming: &Incoming, item: Value) -> Value {
        json!({
            "msg":{"from_user_id":"","to_user_id":account.ilink_user_id,
                "client_id":incoming.client_id(account),"message_type":2,"message_state":2,
                "context_token":incoming.context,"item_list":[item]},
            "base_info":base_info()
        })
    }

    pub fn send(&self, account: &Account, incoming: &Incoming, item: Value) -> Outcome {
        let response = self.post(&account.base, "sendmessage", Some(&account.token),
            &Self::payload(account, incoming, item))
            .and_then(|request| self.json(request, Duration::from_secs(15)));
        response.as_ref().map_or(Outcome::Unknown, submission)
    }
}

fn response_code(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

// A transport response can establish submission, never recipient delivery.
// Malformed status fields must not turn uncertainty into a retryable rejection.
fn submission(v: &Value) -> Outcome {
    for key in ["ret", "errcode"] {
        if let Some(value) = v.get(key) {
            match response_code(value) {
                None => return Outcome::Unknown,
                Some(0) => {}
                Some(_) => return Outcome::Rejected,
            }
        }
    }
    if v.get("ret").is_some() || positive_id(&v["message_id"]).is_some() {
        Outcome::Submitted
    } else {
        Outcome::Unknown
    }
}

fn rejected(v: &Value) -> bool {
    ["ret", "errcode"]
        .iter()
        .any(|key| v.get(key).is_some_and(|value| response_code(value) != Some(0)))
}

fn base_info() -> Value {
    json!({"channel_version":VERSION,"bot_agent":"ArchiveCLI"})
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecrypt;

    fn local_api() -> Weixin {
        let mut api = Weixin::new().unwrap();
        api.client = Client::builder().no_proxy()
            .redirect(reqwest::redirect::Policy::none()).retry(reqwest::retry::never())
            .build().unwrap();
        api
    }

    fn mock_updates(api: &Weixin, response: &'static str, stalled: bool) -> (RequestBuilder, std::thread::JoinHandle<()>) {
        use std::{io::Read, net::TcpListener, thread};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let request = api.client.post(format!("http://{}/getupdates", listener.local_addr().unwrap()));
        let server = thread::spawn(move || {
            let start = Instant::now();
            let mut socket = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && start.elapsed() < Duration::from_secs(3) =>
                        thread::sleep(Duration::from_millis(5)),
                    Err(e) => panic!("mock accept: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
                assert!(header.len() < 8192);
            }
            if !response.is_empty() {
                let length = response.len() + usize::from(stalled);
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{response}").unwrap();
            }
            if stalled {
                match socket.read(&mut [0]) {
                    Ok(0) => {}
                    Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted) => {}
                    other => panic!("request still alive after interruption: {other:?}"),
                }
                assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
            }
        });
        (request, server)
    }

    #[test]
    fn cancel_long_poll_before_headers_or_during_body_preserves_cursor_and_disconnects() {
        let api = local_api();
        let account = Account {
            token: "synthetic".into(), ilink_bot_id: "bot".into(),
            ilink_user_id: "owner".into(), base: API.into(),
        };
        for partial in ["", "{"] {
            let mut state = Session { cursor: "original".into(), ..Session::default() };
            let (request, server) = mock_updates(&api, partial, true);
            let start = Instant::now();
            let response = Weixin::response_body(request, Duration::from_secs(42));
            let changed = api.poll_updates(response, &account, &mut state, 1000, || {
                Ok(start.elapsed() >= Duration::from_millis(320))
            }).unwrap();
            assert!((Duration::from_millis(320)..Duration::from_secs(2)).contains(&start.elapsed()));
            assert!(!changed && state.pending.is_empty() && state.cursor == "original");
            server.join().unwrap();
        }
        let mut state = Session { cursor: "original".into(), ..Session::default() };
        let (request, server) = mock_updates(&api, "{", true);
        let response = Weixin::response_body(request, Duration::from_millis(400));
        let error = api.poll_updates(response, &account, &mut state, 1000, || Ok(false)).unwrap_err();
        assert_eq!(error.code, "E_PICKUP_TIMEOUT");
        assert!(state.pending.is_empty() && state.cursor == "original");
        server.join().unwrap();
    }

    #[test]
    fn response_interruption_wins_before_parse_or_queue_and_control_errors_propagate() {
        use std::cell::Cell;
        let api = local_api();
        let account = Account {
            token: "synthetic".into(), ilink_bot_id: "bot".into(),
            ilink_user_id: "owner".into(), base: API.into(),
        };
        let mut state = Session { cursor: "original".into(), ..Session::default() };
        const BODY: &str = r#"{"ret":0,"msgs":[{"message_id":3,"message_type":1,"message_state":2,"create_time_ms":1001,"from_user_id":"owner","to_user_id":"bot","context_token":"ctx","item_list":[{"type":1,"text_item":{"text":"测试"}}]}],"get_updates_buf":"advanced"}"#;
        for (response, interrupt_at) in [("invalid JSON", 2), (BODY, 3), (BODY, 0)] {
            let (request, server) = mock_updates(&api, response, false);
            let checks = Cell::new(0);
            let response = Weixin::response_body(request, Duration::from_secs(42));
            let changed = api.poll_updates(response, &account, &mut state, 1000, || {
                checks.set(checks.get() + 1);
                Ok(checks.get() == interrupt_at)
            }).unwrap();
            server.join().unwrap();
            assert_eq!(changed, interrupt_at == 0);
            assert_eq!(state.pending.len(), usize::from(changed));
            assert_eq!(state.cursor, if changed { "advanced" } else { "original" });
        }
        let (request, server) = mock_updates(&api, "invalid JSON", false);
        let checked = Cell::new(false);
        let response = Weixin::response_body(request, Duration::from_secs(42));
        let error = api.poll_updates(response, &account, &mut state, 1000, || {
            if checked.replace(true) { Err(failure("E_CONTROL_TEST")) } else { Ok(false) }
        }).unwrap_err();
        server.join().unwrap();
        assert_eq!(error.code, "E_CONTROL_TEST");
        assert_eq!(state.cursor, "advanced");
        assert_eq!(state.pending.len(), 1);

        // After a resume the very same unclaimed update is now history.
        let mut resumed = Session { cursor: "original".into(), ..Session::default() };
        let (request, server) = mock_updates(&api, BODY, false);
        let response = Weixin::response_body(request, Duration::from_secs(42));
        assert!(api.poll_updates(response, &account, &mut resumed, 1002, || Ok(false)).unwrap());
        server.join().unwrap();
        assert_eq!(resumed.cursor, "advanced");
        assert!(resumed.pending.is_empty());
        assert_eq!(resumed.ignored, 1);
    }

    #[test]
    fn only_direct_owner_messages_are_queued_and_ids_survive_replay() {
        let account = Account {
            token: "example".into(),
            ilink_bot_id: "bot".into(),
            ilink_user_id: "owner".into(),
            base: API.into(),
        };
        let owner = json!({
            "message_id":18446744073709551614_u64,
            "message_state":2, "create_time_ms":crate::domain::now_ms(),
            "from_user_id":"owner","to_user_id":"bot","message_type":1,"context_token":"example",
            "item_list":[{"type":1,"text_item":{"text":"发文稿"}}]
        });
        let mut group = owner.clone();
        group["group_id"] = json!("group");
        let mut outsider = owner.clone();
        outsider["from_user_id"] = json!("someone_else");
        let mut outbound = owner.clone();
        outbound["message_type"] = json!(2);
        let mut state = Session::default();
        let updates =
            json!({"msgs":[group,outsider,outbound,owner.clone(),owner],"get_updates_buf":"new"});
        assert!(Weixin::queue(&account, &mut state, &updates, 1000));
        assert_eq!(state.pending.len(), 1);
        let accepted = state.pending.pop_front().unwrap();
        assert_eq!(accepted.id, "18446744073709551614");
        state.processed.push_back(accepted.id);
        assert!(!Weixin::queue(&account, &mut state, &updates, 1000));
        assert!(state.pending.is_empty());
    }

    #[test]
    fn reject_unbound_incomplete_and_historical_messages_before_search() {
        let account = Account {
            token: "synthetic".into(), ilink_bot_id: "bot".into(),
            ilink_user_id: "owner".into(), base: API.into(),
        };
        let owner = json!({
            "message_id":1, "message_type":1, "message_state":2,
            "create_time_ms":crate::domain::now_ms(), "from_user_id":"owner",
            "to_user_id":"bot", "context_token":"original",
            "item_list":[{"type":1,"text_item":{"text":"发文稿"}}]
        });
        for (key, value) in [
            ("group_id", json!(1234)), ("group_id", json!("any-group")),
            ("to_user_id", Value::Null), ("to_user_id", json!("")),
            ("to_user_id", json!("another-bot")), ("message_state", json!(1)),
            ("delete_time_ms", json!("1000")), ("context_token", json!(" ")),
            ("create_time_ms", json!(1)), ("create_time_ms", Value::Null),
            ("create_time_ms", json!(i64::MAX)), ("message_state", Value::Null),
            ("client_id", json!("archivecli-123")), ("run_id", json!("bot-run")),
            ("item_list", json!([{"type":1,"is_completed":false,"text_item":{"text":"取件"}}])),
            ("item_list", json!([{"type":1,"text_item":{"text":"取件"},"ref_msg":{"title":"转发"}}])),
            ("item_list", json!([{"type":1,"text_item":{"text":"取件"}},{"type":4,"file_item":{}}])),
            ("item_list", json!([{"type":1,"text_item":{"text":"取件"},"tool_call_result_item":{}}])),
        ] {
            let mut wrong = owner.clone();
            wrong[key] = value;
            let mut state = Session::default();
            let updates = json!({"msgs":[wrong],"get_updates_buf":"advanced"});
            assert!(Weixin::queue(&account, &mut state, &updates, 1000));
            assert!(state.pending.is_empty(), "{key} must not authorize pickup");
            assert_eq!(state.cursor, "advanced");
        }
        let mut state = Session::default();
        let updates = json!({"msgs":[owner],"get_updates_buf":"next"});
        let mut rejected = updates.clone();
        rejected["ret"] = json!(-14);
        assert!(!Weixin::queue(&account, &mut state, &rejected, 1000));
        state.owner = "old-owner".into();
        assert!(!Weixin::queue(&account, &mut state, &updates, 1000));
        assert!(state.pending.is_empty() && state.cursor.is_empty());
    }

    #[test]
    fn submission_is_never_inferred_from_a_malformed_or_rejected_response() {
        for (value, expected) in [
            (json!({"ret":0}), Outcome::Submitted),
            (json!({"message_id":"18446744073709551614"}), Outcome::Submitted),
            (json!({"ret":0,"errcode":-14,"message_id":123}), Outcome::Rejected),
            (json!({"ret":"-1","errmsg":"private-response"}), Outcome::Rejected),
            (json!({"ret":null,"message_id":123}), Outcome::Unknown),
            (json!({"errcode":0}), Outcome::Unknown),
            (json!({"message_id":0}), Outcome::Unknown),
            (json!({}), Outcome::Unknown),
        ] {
            assert_eq!(submission(&value), expected);
        }
    }

    #[test]
    fn pending_and_unknown_owner_attempts_keep_their_original_context_across_restart() {
        let account = Account {
            token: "synthetic".into(), ilink_bot_id: "bot".into(),
            ilink_user_id: "owner".into(), base: API.into(),
        };
        let owner = |id: u64, context: &str| json!({
            "message_id":id, "seq":id + 20, "message_type":1, "message_state":2,
            "create_time_ms":crate::domain::now_ms(), "from_user_id":"owner",
            "to_user_id":"bot","context_token":context,
            "item_list":[{"type":1,"text_item":{"text":"发文稿"}}]
        });
        let updates = json!({"msgs":[owner(1,"first"),owner(2,"second")],"get_updates_buf":"next"});
        let mut state = Session::default();
        let root = std::path::PathBuf::from("synthetic-root");
        state.bind_roots(std::slice::from_ref(&root));
        assert!(Weixin::queue(&account, &mut state, &updates, 1000));
        let first = state.pending.pop_front().unwrap();
        state.admit(&account, &first, super::super::ItemKind::Text);
        let mut resumed: Session = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(resumed.recover());
        assert!(!resumed.recover());
        assert_eq!(resumed.unknown_count, 1);
        assert!(!resumed.bind_roots(&[root]));
        let mut replay = updates.clone();
        replay["msgs"][0]["message_id"] = Value::Null;
        assert!(!Weixin::queue(&account, &mut resumed, &replay, 1000));
        assert_eq!(resumed.pending.len(), 1);
        let second = resumed.pending.pop_front().unwrap();
        let payload = Weixin::payload(&account, &second, Weixin::text("synthetic"));
        assert_eq!(payload["msg"]["context_token"], "second");
        assert_eq!(payload["msg"]["to_user_id"], "owner");
        resumed.admit(&account, &second, super::super::ItemKind::UploadFailed);
        resumed.finish(Outcome::Submitted);
        let previous = resumed.last_unknown.as_ref().unwrap();
        assert_eq!(previous.client_id, first.client_id(&account));
        assert_eq!(previous.outcome, Outcome::Unknown);
        let latest = resumed.last_attempt.as_ref().unwrap();
        assert_eq!(latest.client_id, payload["msg"]["client_id"]);
        assert!(matches!(latest.kind, super::super::ItemKind::UploadFailed));
        assert!(!Weixin::queue(&account, &mut resumed, &updates, 1000));
        let next = json!({"msgs":[owner(3,"third")]});
        assert!(Weixin::queue(&account, &mut resumed, &next, 1000));
        assert!(resumed.bind_roots(&["new-root".into()]));
        assert!(resumed.pending.is_empty());
        assert_eq!(resumed.cursor, "next");
    }

    #[test]
    fn media_can_be_decrypted_to_byte_identical_original() {
        let plaintext = "小李课程原件\r\n".as_bytes();
        let key = [9; 16];
        let mut ciphertext = encrypt(plaintext.to_vec(), &key);
        let cipher = Aes128::new((&key).into());
        for block in ciphertext.chunks_exact_mut(16) {
            cipher.decrypt_block(block.into());
        }
        let padding = *ciphertext.last().unwrap() as usize;
        ciphertext.truncate(ciphertext.len() - padding);
        assert_eq!(ciphertext, plaintext);
        assert!(weixin_url("https://novac2c.cdn.weixin.qq.com/c2c/upload").is_ok());
        assert!(weixin_url("https://novac2c.cdn.weixin.qq.com.example.org/upload").is_err());
    }
}
