//! SMS Bridge — single-file build.
//!
//! Read your phone's SMS on the desktop without picking it up. SMS only by
//! design, since RCS isn't reachable through a third-party gateway on Android.
//!
//! Design (locked):
//!   - SMS only. No RCS.
//!   - Pure HTTP client against the SMS Gate (sms-gate.app) Local Server API.
//!     No inbound webhook server, no TLS certs.
//!   - One fetch path, two triggers:
//!       * a 10-minute background timer (keeps conversations warm)
//!       * a manual Refresh button (the 2FA moment)
//!   - Sending via POST.
//!
//! Cargo.toml dependencies:
//!   [dependencies]
//!   iced = { version = "0.13", features = ["tokio"] }
//!   reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }
//!   serde = { version = "1", features = ["derive"] }
//!   serde_json = "1"
//!
//! Run:
//!   export SMSGATE_URL="http://192.168.1.42:8080"
//!   export SMSGATE_USER="your_user"
//!   export SMSGATE_PASS="your_pass"
//!   cargo run

use std::collections::BTreeMap;
use std::time::Duration;

use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{time, Element, Length, Subscription, Task};
use serde::Deserialize;

const POLL_SECS: u64 = 600; // 10-minute background refresh
const FETCH_LIMIT: u32 = 30; // small window; we only want recent arrivals

fn main() -> iced::Result {
    iced::application("SMS Bridge", App::update, App::view)
        .subscription(App::subscription)
        .run_with(App::new)
}

// ===========================================================================
// Gateway — thin HTTP client over the SMS Gate Local Server API.
//
// VERIFY before trusting against your device: the local server's inbound-read
// story has moved across versions. Some builds expose received messages on
// `GET /messages`; older docs route inbound through `POST /messages/inbox/
// export` plus the `sms:received` webhook. Open your gateway's OpenAPI spec
// (the app shows the local base URL, e.g. http://192.168.x.x:8080) and confirm
// the listing path, the response JSON shape (the `Sms` fields are a best
// guess), and whether inbound messages appear there at all. Everything here is
// isolated, so wiring the real schema is a one-place change.
// ===========================================================================

#[derive(Debug, Clone)]
struct GatewayConfig {
    base_url: String, // e.g. "http://192.168.1.42:8080" or a Tailscale IP
    username: String,
    password: String,
}

impl GatewayConfig {
    /// Pull config from env so credentials never live in source.
    ///   SMSGATE_URL, SMSGATE_USER, SMSGATE_PASS
    fn from_env() -> Result<Self, String> {
        let base_url =
            std::env::var("SMSGATE_URL").map_err(|_| "SMSGATE_URL not set".to_string())?;
        let username = std::env::var("SMSGATE_USER").unwrap_or_default();
        let password = std::env::var("SMSGATE_PASS").unwrap_or_default();
        Ok(Self { base_url, username, password })
    }
}

/// One message as the UI cares about it. Lenient on purpose: unknown fields
/// are ignored and missing ones default, so a schema mismatch degrades
/// gracefully instead of failing the whole parse.
#[derive(Debug, Clone, Deserialize)]
struct Sms {
    #[serde(default)]
    id: String,
    /// The other party. For inbound this is the sender; for outbound, the
    /// recipient. Adjust mapping once you confirm the real field names.
    #[serde(default, alias = "phoneNumber", alias = "phoneNumbers", alias = "sender")]
    counterparty: CounterpartyField,
    #[serde(default, alias = "text")]
    message: String,
    /// True if this message was received (inbound) rather than sent.
    #[serde(default)]
    inbound: bool,
    #[serde(default, alias = "timestamp")]
    at: String,
}

/// Accepts either a single string or a list of strings (SMS Gate uses
/// `phoneNumbers` arrays for sends).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(untagged)]
enum CounterpartyField {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl CounterpartyField {
    fn primary(&self) -> String {
        match self {
            CounterpartyField::None => "unknown".to_string(),
            CounterpartyField::One(s) => s.clone(),
            CounterpartyField::Many(v) => {
                v.first().cloned().unwrap_or_else(|| "unknown".into())
            }
        }
    }
}

#[derive(Clone)]
struct GatewayClient {
    http: reqwest::Client,
    cfg: GatewayConfig,
}

impl GatewayClient {
    fn new(cfg: GatewayConfig) -> Self {
        Self { http: reqwest::Client::new(), cfg }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.cfg.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// Both the 10-minute timer tick and the manual Refresh button land here.
    /// `limit` keeps the 2FA refresh cheap.
    async fn fetch_recent(&self, limit: u32) -> Result<Vec<Sms>, String> {
        let resp = self
            .http
            .get(self.url("/3rdparty/v1/messages"))
            .basic_auth(&self.cfg.username, Some(&self.cfg.password))
            .query(&[("limit", limit.to_string())])
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("gateway returned {}", resp.status()));
        }

        resp.json::<Vec<Sms>>()
            .await
            .map_err(|e| format!("decode failed (check the schema): {e}"))
    }

    /// Send an SMS. Confirm the exact field names against your spec.
    async fn send(&self, to: String, text: String) -> Result<(), String> {
        let body = serde_json::json!({
            "message": text,
            "phoneNumbers": [to],
        });

        let resp = self
            .http
            .post(self.url("/3rdparty/v1/messages"))
            .basic_auth(&self.cfg.username, Some(&self.cfg.password))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;

        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("send rejected: {}", resp.status()))
        }
    }
}

// ===========================================================================
// App — Iced 0.13 state, update, view.
// ===========================================================================

#[derive(Debug, Clone)]
enum Message {
    /// Emitted by both the timer tick and the Refresh button.
    Refresh,
    Fetched(Result<Vec<Sms>, String>),
    SelectConversation(String),
    ComposeChanged(String),
    Send,
    Sent(Result<(), String>),
}

struct App {
    client: Option<GatewayClient>,
    /// Source of truth, deduped by id. View derives conversations from this.
    messages: Vec<Sms>,
    selected: Option<String>,
    compose: String,
    fetching: bool,
    status: String,
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let (client, status) = match GatewayConfig::from_env() {
            Ok(cfg) => (Some(GatewayClient::new(cfg)), "Ready.".to_string()),
            Err(e) => (None, format!("Config error: {e}. Set SMSGATE_URL, USER, PASS.")),
        };

        let app = App {
            client,
            messages: Vec::new(),
            selected: None,
            compose: String::new(),
            fetching: false,
            status,
        };

        let boot = if app.client.is_some() {
            Task::done(Message::Refresh)
        } else {
            Task::none()
        };
        (app, boot)
    }

    /// The 10-minute timer. Both this and the button feed Message::Refresh.
    fn subscription(&self) -> Subscription<Message> {
        time::every(Duration::from_secs(POLL_SECS)).map(|_| Message::Refresh)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Refresh => {
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                self.fetching = true;
                self.status = "Refreshing…".into();
                Task::perform(
                    async move { client.fetch_recent(FETCH_LIMIT).await },
                    Message::Fetched,
                )
            }

            Message::Fetched(result) => {
                self.fetching = false;
                match result {
                    Ok(incoming) => {
                        self.ingest(incoming);
                        self.status = format!("Updated · {} messages", self.messages.len());
                    }
                    Err(e) => self.status = format!("Fetch failed: {e}"),
                }
                Task::none()
            }

            Message::SelectConversation(who) => {
                self.selected = Some(who);
                Task::none()
            }

            Message::ComposeChanged(value) => {
                self.compose = value;
                Task::none()
            }

            Message::Send => {
                let (Some(client), Some(to)) = (self.client.clone(), self.selected.clone())
                else {
                    return Task::none();
                };
                let text = std::mem::take(&mut self.compose);
                if text.trim().is_empty() {
                    return Task::none();
                }
                self.status = "Sending…".into();
                Task::perform(async move { client.send(to, text).await }, Message::Sent)
            }

            Message::Sent(result) => {
                match result {
                    // Pull again so the sent message shows up in its thread.
                    Ok(()) => return Task::done(Message::Refresh),
                    Err(e) => self.status = format!("Send failed: {e}"),
                }
                Task::none()
            }
        }
    }

    /// Merge a fetched batch into the store, deduping by id.
    fn ingest(&mut self, incoming: Vec<Sms>) {
        for msg in incoming {
            if msg.id.is_empty() || !self.messages.iter().any(|m| m.id == msg.id) {
                self.messages.push(msg);
            }
        }
    }

    /// Group messages by counterparty for the left pane.
    fn conversations(&self) -> BTreeMap<String, Vec<&Sms>> {
        let mut map: BTreeMap<String, Vec<&Sms>> = BTreeMap::new();
        for m in &self.messages {
            map.entry(m.counterparty.primary()).or_default().push(m);
        }
        map
    }

    fn view(&self) -> Element<Message> {
        let convos = self.conversations();

        // Left: conversation list.
        let mut list = column![text("Conversations").size(18)].spacing(8);
        for who in convos.keys() {
            let selected = self.selected.as_deref() == Some(who.as_str());
            let label = if selected { format!("▸ {who}") } else { who.clone() };
            list = list.push(
                button(text(label))
                    .width(Length::Fill)
                    .on_press(Message::SelectConversation(who.clone())),
            );
        }
        let left = container(scrollable(list))
            .width(Length::FillPortion(1))
            .height(Length::Fill)
            .padding(10);

        // Right: selected thread + compose.
        let mut thread = column![].spacing(6);
        if let Some(who) = &self.selected {
            thread = thread.push(text(who).size(18));
            if let Some(msgs) = convos.get(who) {
                for m in msgs {
                    let prefix = if m.inbound { "←" } else { "→" };
                    thread = thread.push(text(format!("{prefix} {}", m.message)));
                }
            }
        } else {
            thread = thread.push(text("Select a conversation."));
        }

        let compose = row![
            text_input("Type a reply…", &self.compose)
                .on_input(Message::ComposeChanged)
                .on_submit(Message::Send)
                .width(Length::Fill),
            button("Send").on_press(Message::Send),
        ]
        .spacing(8);

        let right = container(
            column![scrollable(thread).height(Length::Fill), compose].spacing(10),
        )
        .width(Length::FillPortion(2))
        .height(Length::Fill)
        .padding(10);

        // Top bar: manual refresh (the 2FA trigger) + status.
        let refresh_label = if self.fetching { "Refreshing…" } else { "Refresh" };
        let top = row![
            button(refresh_label).on_press(Message::Refresh),
            text(&self.status),
        ]
        .spacing(12)
        .padding(10);

        column![top, row![left, right].height(Length::Fill)].into()
    }
}
