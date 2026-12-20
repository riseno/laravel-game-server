//! What a match server tells the app when it registers.

use std::collections::BTreeMap;

use url::{Host, Url};

use crate::Error;
use crate::protocol::RegisterRequest;

/// The most ports a server can have, as the app takes them.
const MOST_PORTS: usize = 16;

/// A server's registration: the app's API, the fleet key, and where players connect. `address`
/// and one port at least are required; the capacity is 1 unless it's set.
///
/// ```
/// use laravel_game_server_client::Registration;
///
/// let registration = Registration::new("https://app.example.com/game", "01K7XRWX0E4CMFRGZ8F5T0XFJN|the fleet key")
///     .address("203.0.113.7")
///     .port("game", 7777)
///     .label("version", "1.4.2");
/// ```
#[derive(Clone)]
#[must_use]
pub struct Registration {
    pub(crate) api_url: String,
    pub(crate) fleet_key: String,
    pub(crate) address: Option<String>,
    pub(crate) ports: BTreeMap<String, u16>,
    pub(crate) labels: BTreeMap<String, String>,
    pub(crate) capacity: u32,
    pub(crate) insecure_http: bool,
}

impl Registration {
    /// A registration with the app's API at `api_url`, its URL and `GAME_SERVER_PATH`, such as
    /// `https://app.example.com/game`, and a key of the server's fleet, from
    /// `laravel game-server:fleet-key`. An `http://` URL is refused outside this machine (see
    /// [`allow_insecure_http`](Self::allow_insecure_http)).
    pub fn new(api_url: impl Into<String>, fleet_key: impl Into<String>) -> Self {
        Self {
            api_url: api_url.into(),
            fleet_key: fleet_key.into(),
            address: None,
            ports: BTreeMap::new(),
            labels: BTreeMap::new(),
            capacity: 1,
            insecure_http: false,
        }
    }

    /// Where players connect: a host name or an IP address. Required.
    ///
    /// ```
    /// # let registration = laravel_game_server_client::Registration::new("https://app.example.com/game", "key");
    /// let registration = registration.address("203.0.113.7");
    /// ```
    pub fn address(mut self, address: impl Into<String>) -> Self {
        self.address = Some(address.into());
        self
    }

    /// A port players or tools connect to, by name, such as `game`: one at least.
    ///
    /// ```
    /// # let registration = laravel_game_server_client::Registration::new("https://app.example.com/game", "key");
    /// let registration = registration.port("game", 7777).port("voice", 7778);
    /// ```
    pub fn port(mut self, name: impl Into<String>, port: u16) -> Self {
        self.ports.insert(name.into(), port);
        self
    }

    /// One of the server's own labels, such as its version: an allocation that asks for it gets
    /// only servers that have it. A key its fleet sets is refused.
    ///
    /// ```
    /// # let registration = laravel_game_server_client::Registration::new("https://app.example.com/game", "key");
    /// let registration = registration.label("version", "1.4.2").label("map", "dust");
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// How many matches the server runs at once: 1 to 100, 1 unless it's set.
    ///
    /// ```
    /// # let registration = laravel_game_server_client::Registration::new("https://app.example.com/game", "key");
    /// let registration = registration.capacity(4);
    /// ```
    pub const fn capacity(mut self, capacity: u32) -> Self {
        self.capacity = capacity;
        self
    }

    /// Take an `http://` API URL of another machine, on a network you trust, such as a private
    /// network between containers. Over `http://` the fleet key, the server token and the signing
    /// secret cross the network in the clear, so without this call `register` refuses such a URL;
    /// `http://` to this machine (`localhost`, `127.0.0.1`, `::1`) needs no call.
    ///
    /// ```
    /// # let fleet_key = "key";
    /// let registration = laravel_game_server_client::Registration::new("http://app:8000/game", fleet_key)
    ///     .allow_insecure_http();
    /// ```
    pub const fn allow_insecure_http(mut self) -> Self {
        self.insecure_http = true;
        self
    }
}

impl Registration {
    /// The app's API URL and the body to send, or what to fix first: the checks the app makes on
    /// the address, the ports and the capacity, made here before anything is sent. The app checks
    /// the labels, as only it knows the fleet's.
    pub(crate) fn check(&self) -> Result<(Url, RegisterRequest), Error> {
        let invalid = |message: String| Err(Error::Invalid(message));
        let api_url = Url::parse(&self.api_url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"));
        let Some(api_url) = api_url else {
            return invalid(format!(
                "Registration::new({:?}, ..) takes the app's URL and GAME_SERVER_PATH, such as https://app.example.com/game",
                self.api_url
            ));
        };
        if api_url.scheme() == "http" && !self.insecure_http && !is_this_machine(&api_url) {
            return invalid(format!(
                "Registration::new({:?}, ..) is http:// to another machine, so the fleet key, the server token and the signing secret would cross the network in the clear: give the app's https:// URL, or call .allow_insecure_http() on a network you trust",
                self.api_url
            ));
        }
        let Some(address) = &self.address else {
            return invalid(
                "Registration::address(..) is required: give the host name or IP address players connect to, such as 203.0.113.7".into(),
            );
        };
        if address.is_empty()
            || address.len() > 253
            || address.contains(|c: char| c.is_whitespace() || c.is_control())
        {
            return invalid(format!(
                "Registration::address({address:?}) isn't a host name or an IP address: give the one players connect to, such as 203.0.113.7"
            ));
        }
        if self.ports.is_empty() || self.ports.len() > MOST_PORTS {
            return invalid(format!(
                "The registration has {} ports: give 1 to {MOST_PORTS} with Registration::port(..), such as .port(\"game\", 7777)",
                self.ports.len()
            ));
        }
        for (name, port) in &self.ports {
            let named = !name.is_empty()
                && name.len() <= 32
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
            if !named || *port == 0 {
                return invalid(format!(
                    "Registration::port({name:?}, {port}) can't be registered: give a name of 1 to 32 of a-z, 0-9 and -, and a port of 1 to 65535"
                ));
            }
        }
        if !(1..=100).contains(&self.capacity) {
            return invalid(format!(
                "Registration::capacity({}) is out of range: give 1 to 100 matches at once",
                self.capacity
            ));
        }
        Ok((
            api_url,
            RegisterRequest {
                address: address.clone(),
                ports: self.ports.clone(),
                capacity: self.capacity,
                labels: self.labels.clone(),
            },
        ))
    }
}

/// Whether `url`'s host is this machine: `localhost`, or a loopback address.
fn is_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain == "localhost" || domain.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Registration")
            .field("api_url", &self.api_url)
            .field("fleet_key", &"[hidden]")
            .field("address", &self.address)
            .field("ports", &self.ports)
            .field("labels", &self.labels)
            .field("capacity", &self.capacity)
            .field("insecure_http", &self.insecure_http)
            .finish()
    }
}
