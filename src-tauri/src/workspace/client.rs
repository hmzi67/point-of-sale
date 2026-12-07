//! HTTP calls to the business workspace API (`pos-*.php` on the licence
//! server). Same server, TLS set-up and wording as `license::client`; the
//! counter authenticates with its own token in `X-Terminal-Token` (shared
//! hosting drops `Authorization` before PHP sees it).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::engine::{PullPage, PushResponse};
use crate::license::client::{api_base, clean_server_message, shared_client, transport_error};

const TOKEN_HEADER: &str = "X-Terminal-Token";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, thiserror::Error)]
pub enum WsError {
    /// No answer (offline, timeout, TLS). Everything stays queued.
    #[error("Could not reach the server ({0})")]
    Offline(String),
    /// The Main Counter is there but answered too slowly (busy). Not the same
    /// as offline: a sale retries rather than selling unchecked.
    #[error("The Main Counter answered too slowly ({0})")]
    Slow(String),
    /// A deliberate refusal; `code` is the server's machine-readable reason.
    #[error("{message}")]
    Refused { status: u16, code: String, message: String },
    #[error("The server returned an unexpected response ({0})")]
    Server(String),
}

impl WsError {
    pub fn code(&self) -> Option<&str> {
        match self {
            WsError::Refused { code, .. } => Some(code),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
    #[serde(default)]
    code: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RemoteBusiness {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub has_data: bool,
    #[serde(default)]
    pub seeding: bool,
    #[serde(default)]
    pub counters: i64,
    #[serde(default)]
    pub max_counters: i64,
    #[serde(default)]
    pub plan: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RemoteCounter {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub install_id: String,
    #[serde(default)]
    pub joined: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Registration {
    pub token: String,
    pub terminal: RemoteCounter,
    pub business: RemoteBusiness,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceStatus {
    pub terminal: RemoteCounter,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Shortage {
    pub item_gid: String,
    pub available: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Reservation {
    pub status: String,
    #[serde(default)]
    pub taken: BTreeMap<String, f64>,
    #[serde(default)]
    pub balances: BTreeMap<String, f64>,
    #[serde(default)]
    pub shortages: Vec<Shortage>,
}

async fn send<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, WsError> {
    let response = request.send().await.map_err(|e| WsError::Offline(transport_error(e)))?;
    let status = response.status();
    let text = response.text().await.map_err(|e| WsError::Offline(e.without_url().to_string()))?;
    if status.is_success() {
        return serde_json::from_str(&text).map_err(|e| WsError::Server(format!("bad JSON: {e}")));
    }
    if status.is_client_error() {
        let body = serde_json::from_str::<ErrorBody>(&text).ok();
        return Err(WsError::Refused {
            status: status.as_u16(),
            code: body.as_ref().and_then(|b| b.code.clone()).unwrap_or_default(),
            message: body
                .map(|b| clean_server_message(&b.error))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16())),
        });
    }
    Err(WsError::Server(format!("HTTP {}", status.as_u16())))
}

fn client() -> Result<&'static reqwest::Client, WsError> {
    shared_client().map_err(|e| WsError::Server(e.to_string()))
}

fn url(path: &str) -> String {
    format!("{}/{path}", api_base())
}

pub async fn register(
    license_key: &str,
    fingerprint: &str,
    install_id: &str,
    name: Option<&str>,
) -> Result<Registration, WsError> {
    // Connecting is a one-off a person waits for; a slow shop line needs more than the default 8 s.
    send(client()?.post(url("pos-terminal-register.php")).timeout(CONNECT_TIMEOUT).json(&json!({
        "license_key": license_key,
        "machine_fingerprint": fingerprint,
        "install_id": install_id,
        "terminal_name": name,
        "platform": std::env::consts::OS,
        "app_version": env!("CARGO_PKG_VERSION"),
    })))
    .await
}

/// `claim_seed` | `complete_seed` | `joined` | `rename`.
pub async fn action(token: &str, action: &str, name: Option<&str>) -> Result<WorkspaceStatus, WsError> {
    send(client()?.post(url("pos-workspace.php")).header(TOKEN_HEADER, token).timeout(CONNECT_TIMEOUT).json(&json!({ "action": action, "name": name }))).await
}

pub async fn push(token: &str, body: &Value) -> Result<PushResponse, WsError> {
    send(client()?.post(url("pos-sync-push.php")).header(TOKEN_HEADER, token).timeout(Duration::from_secs(60)).json(body)).await
}

pub async fn pull(token: &str, since: i64, limit: i64) -> Result<PullPage, WsError> {
    send(
        client()?
            .get(url(&format!("pos-sync-pull.php?since={since}&limit={limit}")))
            .header(TOKEN_HEADER, token)
            .timeout(Duration::from_secs(60)),
    )
    .await
}

/// `pull`, also telling the server what is still waiting here and the last
/// sync error, for the admin panel's counter list.
pub async fn pull_reporting(token: &str, since: i64, limit: i64, pending: i64, last_error: Option<&str>) -> Result<PullPage, WsError> {
    let error: String = last_error.unwrap_or_default().chars().take(200).collect();
    let url = reqwest::Url::parse_with_params(
        &url("pos-sync-pull.php"),
        &[("since", since.to_string()), ("limit", limit.to_string()), ("pending", pending.to_string()), ("error", error)],
    )
    .map_err(|e| WsError::Server(e.to_string()))?;
    send(client()?.get(url).header(TOKEN_HEADER, token).timeout(Duration::from_secs(60))).await
}

/// Short timeout: a cashier is waiting, and no answer means "record the sale
/// offline", not "fail the sale".
pub async fn reserve(token: &str, key: &str, lines: &[(String, f64)]) -> Result<Reservation, WsError> {
    let lines: Vec<Value> = lines.iter().map(|(gid, qty)| json!({ "item_gid": gid, "qty": qty })).collect();
    send(
        client()?
            .post(url("pos-stock-reserve.php"))
            .header(TOKEN_HEADER, token)
            .timeout(Duration::from_secs(4))
            .json(&json!({ "key": key, "lines": lines })),
    )
    .await
}

#[derive(Deserialize)]
struct MediaCheck {
    missing: Vec<String>,
}

/// Which of `names` the business's media store does not have.
pub async fn media_missing(token: &str, names: &[String]) -> Result<Vec<String>, WsError> {
    let check: MediaCheck =
        send(client()?.post(url("pos-media.php")).header(TOKEN_HEADER, token).json(&json!({ "names": names }))).await?;
    Ok(check.missing)
}

pub async fn media_upload(token: &str, name: &str, bytes: Vec<u8>) -> Result<(), WsError> {
    let url = reqwest::Url::parse_with_params(&url("pos-media-upload.php"), &[("name", name)]).map_err(|e| WsError::Server(e.to_string()))?;
    let _: Value = send(
        client()?
            .post(url)
            .header(TOKEN_HEADER, token)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .timeout(Duration::from_secs(120))
            .body(bytes),
    )
    .await?;
    Ok(())
}

/// The file's bytes, or `None` when the business does not have it (yet).
pub async fn media_fetch(token: &str, name: &str) -> Result<Option<Vec<u8>>, WsError> {
    let url = reqwest::Url::parse_with_params(&url("pos-media.php"), &[("name", name)]).map_err(|e| WsError::Server(e.to_string()))?;
    let response = client()?
        .get(url)
        .header(TOKEN_HEADER, token)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| WsError::Offline(transport_error(e)))?;
    match response.status().as_u16() {
        200 => Ok(Some(response.bytes().await.map_err(|e| WsError::Offline(e.without_url().to_string()))?.to_vec())),
        404 => Ok(None),
        status if status < 500 => {
            Err(WsError::Refused { status, code: String::new(), message: format!("The photo could not be downloaded (HTTP {status})") })
        }
        status => Err(WsError::Server(format!("HTTP {status}"))),
    }
}

// ---------------------------------------------------------------------------
// Wi-Fi sync: the same calls, answered by the shop's Main Counter
// (`hub_server`) instead of the cloud. Bodies are sealed (`lan_crypto`).
// ---------------------------------------------------------------------------

use super::lan_crypto::{request_aad, response_aad, LanKey};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;

/// Where the Main Counter is, and how to talk to it.
pub struct HubLink {
    /// `ip:port`
    pub addr: String,
    pub key: LanKey,
    /// This counter's install id.
    pub from: String,
}

/// Plain HTTP on the shop network: no proxy (a system proxy cannot reach a
/// LAN address), short connects.
fn lan_client() -> Result<&'static reqwest::Client, WsError> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            // reqwest needs a crypto provider even for plain HTTP; the same
            // one `license::client` installs (a second install is a no-op).
            let _ = rustls::crypto::ring::default_provider().install_default();
            reqwest::Client::builder()
                .no_proxy()
                .connect_timeout(Duration::from_millis(800))
                .user_agent(concat!("Diwan/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| WsError::Server(e.clone()))
}

/// One sealed request to the Main Counter.
pub async fn hub_call(link: &HubLink, path: &str, body: &Value, timeout: Duration) -> Result<Value, WsError> {
    let timestamp = chrono::Utc::now().timestamp();
    let (nonce, sealed) = link.key.seal(&request_aad(path, &link.from, timestamp), body.to_string().as_bytes());
    let response = lan_client()?
        .post(format!("http://{}{path}", link.addr))
        .header("X-Diwan-From", &link.from)
        .header("X-Diwan-Ts", timestamp.to_string())
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .timeout(timeout)
        .body(sealed)
        .send()
        .await
        .map_err(|e| if e.is_timeout() && !e.is_connect() { WsError::Slow(transport_error(e)) } else { WsError::Offline(transport_error(e)) })?;
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| if e.is_timeout() { WsError::Slow(e.without_url().to_string()) } else { WsError::Offline(e.without_url().to_string()) })?;
    if status == 401 {
        return Err(WsError::Refused {
            status,
            code: "other_business".into(),
            message: "The Main Counter did not accept this counter. Both must use the same licence (and the same clock time, give or take 15 minutes).".into(),
        });
    }
    let Some((_, plain)) = link.key.open(&response_aad(&nonce), &bytes) else {
        return Err(WsError::Server(format!("the Main Counter answered HTTP {status} without a valid seal")));
    };
    let value: Value = serde_json::from_slice(&plain).map_err(|e| WsError::Server(format!("bad JSON: {e}")))?;
    if status == 200 {
        return Ok(value);
    }
    let message = value["error"].as_str().unwrap_or("The Main Counter refused the request").to_string();
    let code = value["code"].as_str().unwrap_or_default().to_string();
    if status >= 500 {
        return Err(WsError::Server(message));
    }
    Err(WsError::Refused { status, code, message })
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, WsError> {
    serde_json::from_value(value).map_err(|e| WsError::Server(format!("bad answer: {e}")))
}

/// Who answers a sync: the cloud (with this counter's token) or the Main Counter.
pub enum Target<'a> {
    Cloud(&'a str),
    Hub(&'a HubLink),
}

impl Target<'_> {
    pub async fn push(&self, body: &Value) -> Result<PushResponse, WsError> {
        match self {
            Target::Cloud(token) => push(token, body).await,
            Target::Hub(link) => decode(hub_call(link, "/push", body, Duration::from_secs(30)).await?),
        }
    }

    pub async fn pull(&self, since: i64, limit: i64, pending: i64, last_error: Option<&str>) -> Result<PullPage, WsError> {
        match self {
            Target::Cloud(token) => pull_reporting(token, since, limit, pending, last_error).await,
            Target::Hub(link) => decode(hub_call(link, "/pull", &json!({ "since": since, "limit": limit }), Duration::from_secs(30)).await?),
        }
    }

    /// The cloud gets its usual 4 s. The Main Counter: an unreachable one
    /// fails at once (the sale is recorded offline); a busy one (many
    /// counters at the same moment) is asked again with the same key, which
    /// is safe — a key is taken once — for up to ~5 s, so a sale is never
    /// recorded unchecked just because the Main Counter was slow.
    pub async fn reserve(&self, key: &str, lines: &[(String, f64)]) -> Result<Reservation, WsError> {
        match self {
            Target::Cloud(token) => reserve(token, key, lines).await,
            Target::Hub(link) => {
                let lines: Vec<Value> = lines.iter().map(|(gid, qty)| json!({ "item_gid": gid, "qty": qty })).collect();
                let body = json!({ "key": key, "lines": lines });
                let mut last = WsError::Offline("no answer".into());
                for wait_ms in [1500, 1500, 2000] {
                    match hub_call(link, "/reserve", &body, Duration::from_millis(wait_ms)).await {
                        Ok(answer) => return decode(answer),
                        Err(e @ WsError::Slow(_)) => last = e,
                        Err(e) => return Err(e),
                    }
                }
                Err(WsError::Offline(last.to_string()))
            }
        }
    }

    pub async fn media_missing(&self, names: &[String]) -> Result<Vec<String>, WsError> {
        match self {
            Target::Cloud(token) => media_missing(token, names).await,
            Target::Hub(link) => {
                let check: MediaCheck = decode(hub_call(link, "/media/missing", &json!({ "names": names }), Duration::from_secs(10)).await?)?;
                Ok(check.missing)
            }
        }
    }

    pub async fn media_upload(&self, name: &str, bytes: Vec<u8>) -> Result<(), WsError> {
        match self {
            Target::Cloud(token) => media_upload(token, name, bytes).await,
            Target::Hub(link) => {
                hub_call(link, "/media/upload", &json!({ "name": name, "data": BASE64.encode(bytes) }), Duration::from_secs(60)).await?;
                Ok(())
            }
        }
    }

    pub async fn media_fetch(&self, name: &str) -> Result<Option<Vec<u8>>, WsError> {
        match self {
            Target::Cloud(token) => media_fetch(token, name).await,
            Target::Hub(link) => {
                let answer = hub_call(link, "/media/fetch", &json!({ "name": name }), Duration::from_secs(60)).await?;
                Ok(answer["data"].as_str().and_then(|d| BASE64.decode(d).ok()))
            }
        }
    }
}

/// What the Main Counter says about itself.
#[derive(Debug, Clone, Deserialize)]
pub struct HubHello {
    pub install: String,
    #[serde(default)]
    pub main: bool,
    #[serde(default)]
    pub epoch: Option<String>,
    #[serde(default)]
    pub term: u64,
    #[serde(default)]
    pub parent: Option<super::engine::HubParent>,
}

pub async fn hub_hello(link: &HubLink, timeout: Duration) -> Result<HubHello, WsError> {
    decode(hub_call(link, "/hello", &json!({}), timeout).await?)
}
