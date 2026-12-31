use crate::net::{Request, Response};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub struct Profile {
  pub user_agent: String,
  pub languages: Vec<String>,
  pub hints: Vec<(&'static str, String)>,
  pub high_entropy: Vec<(&'static str, String)>,
}

fn brand_list(brands: &serde_json::Value) -> String {
  brands.as_array().map(|items| items.iter().map(|item| format!("\"{}\";v=\"{}\"", item["brand"].as_str().unwrap_or(""), item["version"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

fn quoted(value: &serde_json::Value) -> String {
  format!("\"{}\"", value.as_str().unwrap_or(""))
}

fn header_profile(user_agent: String, languages: Vec<String>, data: &serde_json::Value) -> Profile {
  let high = &data["highEntropy"];
  let hints = vec![("sec-ch-ua", brand_list(&data["brands"])), ("sec-ch-ua-mobile", if data["mobile"].as_bool().unwrap_or(false) { "?1".into() } else { "?0".into() }), ("sec-ch-ua-platform", quoted(&data["platform"]))];
  let high_entropy = vec![
    ("sec-ch-ua-arch", quoted(&high["architecture"])),
    ("sec-ch-ua-bitness", quoted(&high["bitness"])),
    ("sec-ch-ua-full-version", quoted(&high["uaFullVersion"])),
    ("sec-ch-ua-full-version-list", brand_list(&high["fullVersionList"])),
    ("sec-ch-ua-model", quoted(&high["model"])),
    ("sec-ch-ua-platform-version", quoted(&high["platformVersion"])),
  ];
  Profile { user_agent, languages, hints, high_entropy }
}

pub fn profile() -> Profile {
  let navigator = crate::impls::navigator::profile();
  header_profile(navigator.user_agent.clone(), navigator.languages.clone(), &navigator.ua_data)
}

fn recorded_profile() -> Profile {
  let parse = |name: &str| crate::machine::raw(name).and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()).unwrap_or_default();
  let profile = parse("profile.json");
  let data = parse("user-agent-data.json");
  let user_agent = profile["userAgent"].as_str().unwrap_or(crate::impls::window::USER_AGENT).to_string();
  let languages = profile["languages"].as_array().map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()).unwrap_or_else(|| vec!["en-US".into(), "en".into()]);
  header_profile(user_agent, languages, &data)
}

pub fn accept_language(languages: &[String]) -> String {
  let mut expanded: Vec<String> = Vec::new();
  for (index, language) in languages.iter().enumerate() {
    expanded.push(language.clone());
    let base = language.split('-').next().unwrap_or(language).to_string();
    let next_base = languages.get(index + 1).map(|next| next.split('-').next().unwrap_or(next).to_string());
    if language.contains('-') && !languages.contains(&base) && !expanded.contains(&base) && next_base.as_deref() != Some(&base) {
      expanded.push(base);
    }
  }
  expanded.iter().enumerate().map(|(index, language)| if index == 0 { language.clone() } else { format!("{language};q={:.1}", (1.0 - index as f64 / 10.0).max(0.1)) }).collect::<Vec<_>>().join(",")
}

fn site_of(host: &str) -> String {
  let parts: Vec<&str> = host.split('.').collect();
  parts[parts.len().saturating_sub(2)..].join(".")
}

fn fetch_site(url: &url::Url, referrer: Option<&url::Url>) -> &'static str {
  let Some(referrer) = referrer else { return "none" };
  if url.origin() == referrer.origin() {
    return "same-origin";
  }
  if site_of(url.host_str().unwrap_or("")) == site_of(referrer.host_str().unwrap_or("")) { "same-site" } else { "cross-site" }
}

pub struct Jar {
  pub cookies: HashMap<String, Vec<(String, String)>>,
  pub high_entropy_origins: Vec<String>,
}

impl Jar {
  pub fn new() -> Jar {
    Jar { cookies: HashMap::new(), high_entropy_origins: Vec::new() }
  }
}

pub fn cookie_header(jar: &Jar, host: &str) -> Option<String> {
  let cookies = jar.cookies.get(host)?;
  if cookies.is_empty() {
    return None;
  }
  Some(cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; "))
}

pub fn seed_cookies(jar: &mut Jar, host: &str, values: &[String]) {
  store_cookies(jar, host, values);
}

pub(crate) fn store_cookies(jar: &mut Jar, host: &str, values: &[String]) {
  let entry = jar.cookies.entry(host.to_string()).or_default();
  for value in values {
    let pair = value.split(';').next().unwrap_or("");
    let Some(index) = pair.find('=') else { continue };
    let name = pair[..index].trim().to_string();
    let cookie = pair[index + 1..].trim().to_string();
    if std::env::var("CF_LOG").is_ok() {
      eprintln!("         set-cookie {host} {name} {} chars", cookie.len());
    }
    let lower = value.to_ascii_lowercase();
    entry.retain(|(existing, _)| *existing != name);
    if !(lower.contains("max-age=-") || lower.contains("max-age=0") || lower.contains("expires=thu, 01 jan 1970")) {
      entry.push((name, cookie));
    }
  }
}

pub fn headers_for(profile: &Profile, jar: &Jar, request: &Request) -> Vec<(String, String)> {
  let url = url::Url::parse(&request.url).expect("absolute url");
  let referrer = request.referrer.as_deref().and_then(|referrer| url::Url::parse(referrer).ok());
  let site = fetch_site(&url, referrer.as_ref());
  let origin = url.origin().ascii_serialization();
  let high = jar.high_entropy_origins.contains(&origin);
  let hint = |name: &str| -> Option<String> { profile.hints.iter().chain(profile.high_entropy.iter().filter(|_| high)).find(|(key, _)| *key == name).map(|(_, value)| value.clone()) };
  let mut out: Vec<(String, String)> = Vec::new();
  let mut add = |name: &str, value: Option<String>| {
    if let Some(value) = value {
      out.push((name.to_string(), value));
    }
  };
  let request_header = |name: &str| request.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.clone());
  let referer = referrer.as_ref().map(|referrer| if site == "cross-site" { format!("{}/", referrer.origin().ascii_serialization()) } else { referrer.to_string() });
  let omit_cookies = request.context == "worker" && request_header("x-credentials").as_deref() == Some("omit");
  let cookie = if omit_cookies { None } else { cookie_header(jar, url.host_str().unwrap_or("")) };
  let language = accept_language(&profile.languages);
  if request.kind == "document" {
    add("pragma", Some("no-cache".into()));
    add("cache-control", Some("no-cache".into()));
    for name in ["sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform"] {
      add(name, hint(name));
    }
    add("upgrade-insecure-requests", Some("1".into()));
    add("user-agent", Some(profile.user_agent.clone()));
    add("accept", Some("text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7".into()));
    if request.method == "POST" {
      add("origin", Some(referrer.as_ref().map(|referrer| referrer.origin().ascii_serialization()).unwrap_or(origin.clone())));
      add("content-type", Some("application/x-www-form-urlencoded".into()));
    }
    add("sec-fetch-site", Some(site.into()));
    add("sec-fetch-mode", Some("navigate".into()));
    if request.context == "page" {
      add("sec-fetch-user", Some("?1".into()));
    }
    add("sec-fetch-dest", Some(if request.context == "iframe" { "iframe".into() } else { "document".into() }));
    if request.context == "iframe" {
      add("sec-fetch-storage-access", Some("active".into()));
    }
    add("referer", referer);
    add("accept-encoding", Some("gzip, deflate, br, zstd".into()));
    add("accept-language", Some(language));
    add("cookie", cookie);
    add("priority", Some("u=0, i".into()));
    return out;
  }
  let order = ["sec-ch-ua-full-version-list", "sec-ch-ua-platform", "sec-ch-ua", "sec-ch-ua-bitness", "sec-ch-ua-model", "sec-ch-ua-mobile", "sec-ch-ua-arch", "sec-ch-ua-full-version", "sec-ch-ua-platform-version"];
  if let Some(body) = &request.body {
    add("content-length", Some(body.len().to_string()));
  }
  add("pragma", Some("no-cache".into()));
  add("cache-control", Some("no-cache".into()));
  for name in &order[..2] {
    add(name, hint(name));
  }
  add("cf-chl", request_header("cf-chl"));
  add("user-agent", Some(profile.user_agent.clone()));
  for name in &order[2..4] {
    add(name, hint(name));
  }
  add("content-type", request_header("content-type"));
  add("cf-chl-ra", request_header("cf-chl-ra"));
  for name in &order[4..] {
    add(name, hint(name));
  }
  add("accept", Some(if request.kind == "image" { "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8".into() } else { "*/*".into() }));
  if request.method != "GET" || request.kind == "fetch" {
    add("origin", referrer.as_ref().map(|referrer| referrer.origin().ascii_serialization()));
  }
  add("sec-fetch-site", Some(if site == "none" { "same-origin".into() } else { site.into() }));
  add("sec-fetch-mode", Some(if matches!(request.kind, "script" | "image") { "no-cors".into() } else { "cors".into() }));
  add("sec-fetch-dest", Some(match request.kind {
    "script" => "script".into(),
    "image" => "image".into(),
    _ => "empty".into(),
  }));
  add("referer", referer);
  add("accept-encoding", Some("gzip, deflate, br, zstd".into()));
  add("accept-language", Some(language));
  add("cookie", cookie);
  add("priority", Some(match request.kind {
    "script" => "u=1".into(),
    "image" => "i".into(),
    _ => "u=1, i".into(),
  }));
  out
}

#[derive(Clone, Debug)]
pub struct Exit {
  pub address: String,
  pub colo: String,
  pub country: String,
}

pub const TRACE_URL: &str = "https://challenges.cloudflare.com/cdn-cgi/trace";

pub fn parse_exit(trace: &str) -> Exit {
  let field = |name: &str| trace.lines().find_map(|line| line.strip_prefix(&format!("{name}="))).unwrap_or("-").to_string();
  Exit { address: field("ip"), colo: field("colo"), country: field("loc") }
}

pub fn record_exit(trace: &str) {
  crate::session::current().record_exit(parse_exit(trace));
}

pub fn fetch_chain(url: &str, hops: usize, proxy: Option<&str>, jar: Arc<Mutex<Jar>>) -> Result<Vec<Response>, String> {
  let url = url.to_string();
  let proxy = proxy.map(str::to_string);
  runtime().block_on(async move {
    let mut builder = wreq::Client::builder().emulation(chrome_emulation()).redirect(wreq::redirect::Policy::none());
    if let Some(proxy) = proxy.as_deref() {
      builder = builder.proxy(wreq::Proxy::all(proxy).map_err(|error| error.to_string())?);
    }
    let client = builder.build().map_err(|error| error.to_string())?;
    let profile = profile();
    let host = url::Url::parse(&url).map_err(|error| error.to_string())?.host_str().unwrap_or("").to_string();
    let allowed = vec![host, "challenges.cloudflare.com".to_string()];
    let mut chain = Vec::new();
    let mut next = Some((url.clone(), None));
    while let Some((target, referrer)) = next.take() {
      let request = Request { method: "GET".into(), url: target.clone(), headers: Vec::new(), body: None, context: "page", kind: "document", referrer };
      let response = perform(&client, &profile, &jar, &allowed, request).await?;
      let location = response.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("location")).map(|(_, value)| value.clone());
      let status = response.status;
      chain.push(response);
      if chain.len() >= hops.max(1) {
        break;
      }
      if (300..400).contains(&status) {
        let resolved = location.map(|location| crate::impls::location::resolve_url(&target, &location)).unwrap_or(target.clone());
        next = Some((resolved, Some(target)));
      }
    }
    Ok(chain)
  })
}

pub fn probe_exit(proxy: Option<&str>) -> Result<Exit, String> {
  let proxy = proxy.map(str::to_string);
  runtime().block_on(async move {
    let proxy = proxy.as_deref();
    let mut builder = wreq::Client::builder().emulation(chrome_emulation()).redirect(wreq::redirect::Policy::none());
    if let Some(proxy) = proxy {
      builder = builder.proxy(wreq::Proxy::all(proxy).map_err(|error| error.to_string())?);
    }
    let client = builder.build().map_err(|error| error.to_string())?;
    let jar = Arc::new(Mutex::new(Jar::new()));
    let request = Request { method: "GET".into(), url: TRACE_URL.to_string(), headers: Vec::new(), body: None, context: "warmup", kind: "other", referrer: None };
    let allowed = ["challenges.cloudflare.com".to_string()];
    let response = perform(&client, &recorded_profile(), &jar, &allowed, request).await?;
    Ok(parse_exit(&String::from_utf8_lossy(&response.body)))
  })
}

fn secondary_client(proxy: &str) -> Option<wreq::Client> {
  static CLIENTS: std::sync::OnceLock<Mutex<HashMap<String, wreq::Client>>> = std::sync::OnceLock::new();
  let mut clients = CLIENTS.get_or_init(Default::default).lock().unwrap();
  if let Some(client) = clients.get(proxy) {
    return Some(client.clone());
  }
  let client = wreq::Client::builder().emulation(chrome_emulation()).redirect(wreq::redirect::Policy::none()).pool_max_idle_per_host(1).proxy(wreq::Proxy::all(proxy).ok()?).build().ok()?;
  clients.insert(proxy.to_string(), client.clone());
  Some(client)
}

fn secondary_eligible(request: &Request) -> bool {
  request.method == "GET" && request.context == "page" && request.kind == "script" && request.url.contains("/cdn-cgi/challenge-platform/") && request.url.contains("/orchestrate/")
}

pub type Outgoing = tokio::sync::mpsc::UnboundedSender<(u64, Request, Sender<crate::net::Event>)>;

pub fn check_proxy(value: &str) -> Result<(), String> {
  wreq::Proxy::all(value).map(|_| ()).map_err(|error| format!("{value}: {error}"))
}

pub fn runtime() -> &'static tokio::runtime::Runtime {
  static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
  RUNTIME.get_or_init(|| {
    let threads = std::env::var("CF_NET_THREADS").ok().and_then(|value| value.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map(|count| count.get()).unwrap_or(4));
    tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().thread_name("cf-net").build().expect("network runtime")
  })
}

const REQUEST_OVERHEAD_UP: u64 = 600;
const RESPONSE_OVERHEAD_DOWN: u64 = 300;
const HANDSHAKES_UP: u64 = 4_000;
const HANDSHAKES_DOWN: u64 = 12_000;

pub fn start(allowed: Vec<String>, proxy: Option<String>, client: Option<wreq::Client>, secondary: Option<String>, session: Arc<crate::session::Session>, request_timeout: Option<std::time::Duration>, traffic: Option<Arc<crate::Traffic>>) -> Outgoing {
  let jar = session.jar.clone();
  if let Some(traffic) = &traffic {
    traffic.add(HANDSHAKES_UP, HANDSHAKES_DOWN);
  }
  let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(u64, Request, Sender<crate::net::Event>)>();
  let profile = Arc::new(profile());
  runtime().spawn(async move {
    let client = client.unwrap_or_else(|| {
      let mut builder = wreq::Client::builder().emulation(chrome_emulation()).redirect(wreq::redirect::Policy::none()).pool_max_idle_per_host(4);
      if let Some(proxy) = proxy.and_then(|proxy| wreq::Proxy::all(proxy).ok()) {
        builder = builder.proxy(proxy);
      }
      builder.build().expect("http client")
    });
    let secondary = secondary.as_deref().and_then(secondary_client);
    while let Some((id, request, replies)) = receiver.recv().await {
      let routed = secondary.as_ref().filter(|_| secondary_eligible(&request));
      let counted = routed.is_none();
      if routed.is_some() && std::env::var("CF_LOG").is_ok() {
        eprintln!("         secondary proxy {} {}", request.method, &request.url[..request.url.len().min(110)]);
      }
      let client = routed.unwrap_or(&client).clone();
      let jar = jar.clone();
      let profile = profile.clone();
      let allowed = allowed.clone();
      let session = session.clone();
      let traffic = traffic.clone();
      tokio::spawn(async move {
        let sent = request.body.as_ref().map_or(0, |body| body.len() as u64) + REQUEST_OVERHEAD_UP;
        let result = match request_timeout {
          None => perform(&client, &profile, &jar, &allowed, request).await,
          Some(limit) => {
            let host = url::Url::parse(&request.url).ok().and_then(|url| url.host_str().map(str::to_string)).unwrap_or_default();
            match tokio::time::timeout(limit, perform(&client, &profile, &jar, &allowed, request)).await {
              Ok(result) => result,
              Err(_) => {
                session.halt(crate::session::Halt::NetworkStalled { host, limit });
                Err(format!("no answer within {} ms", limit.as_millis()))
              }
            }
          }
        };
        if let Some(traffic) = traffic.as_ref().filter(|_| counted) {
          let received = result.as_ref().map_or(0, |response| response.encoded_size as u64 + RESPONSE_OVERHEAD_DOWN);
          traffic.add(sent, received);
        }
        let _ = replies.send(crate::net::Event::Net(id, result));
      });
    }
  });
  sender
}

pub const TLS_PROFILE: &str = "Chrome 159 (BoringSSL)";

fn chrome_emulation() -> wreq::Emulation {
  crate::chrome159::emulation()
}

async fn perform(client: &wreq::Client, profile: &Profile, jar: &Arc<Mutex<Jar>>, allowed: &[String], request: Request) -> Result<Response, String> {
  if request.url.starts_with("data:") {
    let payload = request.url.split_once(',').map(|(_, payload)| payload.to_string()).unwrap_or_default();
    return Ok(Response { status: 200, headers: Vec::new(), body: payload.into_bytes(), url: request.url.clone(), protocol: String::new(), encoded_size: 0 });
  }
  let url = url::Url::parse(&request.url).map_err(|error| error.to_string())?;
  let host = url.host_str().unwrap_or("").to_string();
  if !allowed.iter().any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}"))) {
    return Err(format!("host not allowed for live requests: {host}"));
  }
  let headers = {
    let jar = jar.lock().unwrap();
    headers_for(profile, &jar, &request)
  };
  if request.kind == "document" && std::env::var("CF_LOG").is_ok() {
    eprintln!("         {} {} headers {:?}", request.method, &request.url[..request.url.len().min(80)], headers.iter().map(|(name, value)| format!("{name}={}", &value[..value.len().min(40)])).collect::<Vec<_>>());
  }
  let method = wreq::Method::from_bytes(request.method.as_bytes()).map_err(|error| error.to_string())?;
  let mut builder = client.request(method, url.as_str());
  let mut map = wreq::header::HeaderMap::new();
  let mut order = wreq::header::OrigHeaderMap::new();
  for (name, value) in &headers {
    if name == "content-length" {
      continue;
    }
    if let (Ok(name), Ok(value)) = (wreq::header::HeaderName::from_bytes(name.as_bytes()), wreq::header::HeaderValue::from_str(value)) {
      order.insert(name.clone());
      map.append(name, value);
    }
  }
  builder = builder.headers(map).orig_headers(order);
  if let Some(body) = request.body.clone() {
    builder = builder.body(body);
  }
  let response = builder.send().await.map_err(|error| format!("{error}"))?;
  let status = response.status().as_u16();
  if std::env::var("CF_LOG").is_ok() {
    eprintln!("         {status} {} {}", request.kind, &request.url[..request.url.len().min(110)]);
  }
  let protocol = match response.version() {
    wreq::Version::HTTP_2 => "h2",
    wreq::Version::HTTP_3 => "h3",
    _ => "http/1.1",
  }
  .to_string();
  let mut set_cookies = Vec::new();
  let mut flat: Vec<(String, String)> = Vec::new();
  for (name, value) in response.headers() {
    let value = value.to_str().unwrap_or("").to_string();
    if name.as_str() == "set-cookie" {
      set_cookies.push(value.clone());
    }
    match flat.iter_mut().find(|(existing, _)| existing == name.as_str()) {
      Some(entry) => entry.1 = format!("{}, {value}", entry.1),
      None => flat.push((name.as_str().to_string(), value)),
    }
  }
  {
    let mut jar = jar.lock().unwrap();
    store_cookies(&mut jar, &host, &set_cookies);
    if flat.iter().any(|(name, _)| name == "accept-ch" || name == "critical-ch") {
      let origin = url.origin().ascii_serialization();
      if !jar.high_entropy_origins.contains(&origin) {
        jar.high_entropy_origins.push(origin);
      }
    }
  }
  let encoded_size = flat.iter().find(|(name, _)| name == "content-length").and_then(|(_, value)| value.parse().ok()).unwrap_or(0);
  let raw = response.bytes().await.map_err(|error| format!("{error}"))?.to_vec();
  let encoding = flat.iter().find(|(name, _)| name == "content-encoding").map(|(_, value)| value.trim().to_ascii_lowercase()).unwrap_or_default();
  let body = decode_body(&raw, &encoding);
  let _ = encoded_size;
  Ok(Response { status, headers: flat, encoded_size: raw.len(), body, url: request.url, protocol })
}

pub struct ExactResponse {
  pub status: u16,
  pub protocol: String,
  pub headers: Vec<(String, String)>,
  pub set_cookies: Vec<String>,
  pub body: Vec<u8>,
}

pub fn send_exact(url: &str, method: &str, headers: &[(String, String)], body: Option<Vec<u8>>, proxy: Option<&str>, timeout: std::time::Duration) -> Result<ExactResponse, String> {
  let url = url::Url::parse(url).map_err(|error| error.to_string())?;
  let method = wreq::Method::from_bytes(method.as_bytes()).map_err(|error| error.to_string())?;
  let proxy = proxy.map(str::to_string);
  let headers = headers.to_vec();
  runtime().block_on(async move {
    let mut builder = wreq::Client::builder().emulation(chrome_emulation()).redirect(wreq::redirect::Policy::none()).timeout(timeout);
    if let Some(proxy) = proxy.as_deref() {
      builder = builder.proxy(wreq::Proxy::all(proxy).map_err(|error| error.to_string())?);
    }
    let client = builder.build().map_err(|error| error.to_string())?;
    let mut map = wreq::header::HeaderMap::new();
    let mut order = wreq::header::OrigHeaderMap::new();
    for (name, value) in &headers {
      if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("host") {
        continue;
      }
      let name = wreq::header::HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()).map_err(|error| format!("header {name}: {error}"))?;
      let value = wreq::header::HeaderValue::from_str(value).map_err(|error| format!("header {name}: {error}"))?;
      order.insert(name.clone());
      map.append(name, value);
    }
    let mut request = client.request(method, url.as_str()).headers(map).orig_headers(order);
    if let Some(body) = body {
      request = request.body(body);
    }
    let response = request.send().await.map_err(|error| format!("{error}"))?;
    let status = response.status().as_u16();
    let protocol = match response.version() {
      wreq::Version::HTTP_2 => "h2",
      wreq::Version::HTTP_3 => "h3",
      _ => "http/1.1",
    }
    .to_string();
    let mut set_cookies = Vec::new();
    let mut flat: Vec<(String, String)> = Vec::new();
    for (name, value) in response.headers() {
      let value = value.to_str().unwrap_or("").to_string();
      if name.as_str() == "set-cookie" {
        set_cookies.push(value.clone());
        continue;
      }
      match flat.iter_mut().find(|(existing, _)| existing == name.as_str()) {
        Some(entry) => entry.1 = format!("{}, {value}", entry.1),
        None => flat.push((name.as_str().to_string(), value)),
      }
    }
    let raw = response.bytes().await.map_err(|error| format!("{error}"))?.to_vec();
    let encoding = flat.iter().find(|(name, _)| name == "content-encoding").map(|(_, value)| value.trim().to_ascii_lowercase()).unwrap_or_default();
    let body = decode_body(&raw, &encoding);
    if body.len() != raw.len() || !encoding.is_empty() {
      flat.retain(|(name, _)| name != "content-encoding" && name != "content-length");
    }
    Ok(ExactResponse { status, protocol, headers: flat, set_cookies, body })
  })
}

pub(crate) fn decode_body(raw: &[u8], encoding: &str) -> Vec<u8> {
  use std::io::Read;
  let mut out = Vec::new();
  let decoded = match encoding {
    "br" => brotli::Decompressor::new(raw, 4096).read_to_end(&mut out).is_ok(),
    "gzip" => flate2::read::GzDecoder::new(raw).read_to_end(&mut out).is_ok(),
    "deflate" => flate2::read::ZlibDecoder::new(raw).read_to_end(&mut out).is_ok(),
    "zstd" => zstd::stream::read::Decoder::new(raw).and_then(|mut decoder| decoder.read_to_end(&mut out)).is_ok(),
    _ => false,
  };
  if decoded { out } else { raw.to_vec() }
}

#[cfg(test)]
mod tests {
  use crate::session::{Halt, Session};
  use std::time::{Duration, Instant};

  #[test]
  fn a_request_past_its_timeout_halts_the_session() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("address").port();
    let held = std::thread::spawn(move || listener.accept().map(|(stream, _)| stream));
    let session = Session::new(3, None);
    let traffic = std::sync::Arc::new(crate::Traffic::default());
    let outgoing = super::start(vec!["127.0.0.1".into()], None, None, None, session.clone(), Some(Duration::from_millis(300)), Some(traffic.clone()));
    let (replies, events) = std::sync::mpsc::channel();
    let request = crate::net::Request { method: "GET".into(), url: format!("http://127.0.0.1:{port}/"), headers: Vec::new(), body: None, context: "page", kind: "document", referrer: None };
    let started = Instant::now();
    outgoing.send((1, request, replies)).expect("send");
    let event = events.recv_timeout(Duration::from_secs(5)).expect("reply");
    assert!(started.elapsed() < Duration::from_secs(2));
    let crate::net::Event::Net(1, Err(reason)) = event else { panic!("expected a failed request") };
    assert!(reason.contains("no answer within 300 ms"), "{reason}");
    assert_eq!(session.halted(), Some(Halt::NetworkStalled { host: "127.0.0.1".into(), limit: Duration::from_millis(300) }));
    assert_eq!(traffic.up(), super::HANDSHAKES_UP + super::REQUEST_OVERHEAD_UP);
    assert_eq!(traffic.down(), super::HANDSHAKES_DOWN);
    drop(held);
  }

  #[test]
  fn only_the_orchestrate_script_goes_through_the_secondary_proxy() {
    let request = |method: &str, context: &'static str, kind: &'static str, url: &str| crate::net::Request { method: method.into(), url: url.into(), headers: Vec::new(), body: None, context, kind, referrer: None };
    let orchestrate = "https://uam.proofofbot.de/cdn-cgi/challenge-platform/h/g/orchestrate/chl_page/v1?ray=a675a75ed8cc3291";
    assert!(super::secondary_eligible(&request("GET", "page", "script", orchestrate)));
    assert!(!super::secondary_eligible(&request("GET", "page", "document", orchestrate)));
    assert!(!super::secondary_eligible(&request("POST", "page", "xhr", "https://uam.proofofbot.de/cdn-cgi/challenge-platform/h/g/fo/1029449796:1796833333:3nWCyEo3")));
    assert!(!super::secondary_eligible(&request("GET", "page", "script", "https://challenges.cloudflare.com/turnstile/v0/g/2ce35964cc79/api.js?onload=_a26c&render=e")));
  }

  #[test]
  fn a_set_cancel_flag_halts_the_session() {
    let session = Session::new(4, None);
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    session.set_cancel(flag.clone());
    assert_eq!(session.halted(), None);
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(session.halted(), Some(Halt::Cancelled));
  }
}
