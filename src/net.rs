use crate::host;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};

#[derive(Clone, Debug)]
pub struct Request {
  pub method: String,
  pub url: String,
  pub headers: Vec<(String, String)>,
  pub body: Option<Vec<u8>>,
  pub context: &'static str,
  pub kind: &'static str,
  pub referrer: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Response {
  pub status: u16,
  pub headers: Vec<(String, String)>,
  pub body: Vec<u8>,
  pub url: String,
  pub protocol: String,
  pub encoded_size: usize,
}

impl Response {
  pub fn header(&self, name: &str) -> Option<&str> {
    self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
  }
}

pub enum Event {
  Net(u64, Result<Response, String>),
  WorkerMessage(crate::dom::ObjId, Vec<u8>),
}

/// One recorded response, embedded mode only (local patch, see VENDORED.md):
/// the page's own fetch/XHR bodies, which the JS realm would otherwise keep
/// to itself.
#[derive(Clone, Debug)]
pub struct CapturedResponse {
  pub method: String,
  pub url: String,
  pub status: u16,
  pub body: String,
}

thread_local! {
  static CAPTURE: RefCell<Vec<CapturedResponse>> = const { RefCell::new(Vec::new()) };
  static CAPTURE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_capture(on: bool) {
  CAPTURE_ON.with(|flag| flag.set(on));
  CAPTURE.with(|captured| captured.borrow_mut().clear());
}

pub fn take_captured() -> Vec<CapturedResponse> {
  CAPTURE.with(|captured| std::mem::take(&mut *captured.borrow_mut()))
}

pub fn captured_has(needle: &str) -> bool {
  CAPTURE.with(|captured| captured.borrow().iter().any(|response| response.body.contains(needle)))
}

pub type Continuation = Box<dyn for<'s, 'i> FnOnce(&mut v8::PinScope<'s, 'i>, Result<Response, String>)>;

pub struct Sent {
  pub request: Request,
  pub at: f64,
  pub finished_at: Option<f64>,
  pub status: Option<u16>,
  pub response_bytes: usize,
  pub response: Option<ResponseMeta>,
}

#[derive(Clone, Debug, Default)]
pub struct ResponseMeta {
  pub status: u16,
  pub headers: Vec<(String, String)>,
  pub protocol: String,
  pub encoded_size: usize,
  pub decoded_size: usize,
}

impl ResponseMeta {
  pub fn header(&self, name: &str) -> Option<&str> {
    self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
  }
}

#[derive(Clone)]
pub enum Backend {
  Live(crate::transport::Outgoing),
  Custom(std::sync::Arc<dyn crate::http::Transport>, std::sync::Arc<std::sync::Mutex<crate::transport::Jar>>),
}

pub struct Net {
  pub backend: Option<Backend>,
  pub pending: HashMap<u64, Continuation>,
  pub next_id: u64,
  pub sent: Vec<Sent>,
  pub ids: HashMap<u64, usize>,
  pub receiver: Option<Receiver<Event>>,
  pub sender: Option<Sender<Event>>,
}

thread_local! {
  pub static NET: RefCell<Net> = RefCell::new(Net { backend: None, pending: HashMap::new(), next_id: 1, sent: Vec::new(), ids: HashMap::new(), receiver: None, sender: None });
}

pub fn response_sender_new() -> Sender<Event> {
  let (sender, receiver) = channel();
  NET.with(|net| {
    let mut net = net.borrow_mut();
    net.receiver = Some(receiver);
    net.sender = Some(sender.clone());
  });
  sender
}

pub fn install(backend: Backend) {
  NET.with(|net| net.borrow_mut().backend = Some(backend));
}

pub fn backend() -> Option<Backend> {
  NET.with(|net| net.borrow().backend.clone())
}

pub fn response_sender() -> Sender<Event> {
  NET.with(|net| net.borrow().sender.clone().expect("network installed"))
}

pub fn next_index() -> usize {
  NET.with(|net| net.borrow().sent.len())
}

pub fn send(request: Request, then: Continuation) {
  let at = host::with(|host| host.started.elapsed().as_secs_f64() * 1000.0);
  host::log(format!("request {} {} {} {}", request.context, request.kind, request.method, &request.url[..request.url.len().min(120)]));
  NET.with(|net| {
    let mut net = net.borrow_mut();
    let id = net.next_id;
    net.next_id += 1;
    net.pending.insert(id, then);
    let index = net.sent.len();
    net.sent.push(Sent { request: request.clone(), at, finished_at: None, status: None, response_bytes: 0, response: None });
    net.ids.insert(id, index);
    let sender = net.sender.clone().expect("network installed");
    match net.backend.as_mut() {
      Some(Backend::Live(live)) => {
        let _ = live.send((id, request, sender.clone()));
      }
      Some(Backend::Custom(transport, jar)) => {
        let transport = transport.clone();
        let jar = jar.clone();
        match data_url(&request.url) {
          Some(body) => {
            let response = Response { status: 200, headers: Vec::new(), body, url: request.url.clone(), protocol: String::new(), encoded_size: 0 };
            let _ = sender.send(Event::Net(id, Ok(response)));
          }
          None => {
            let headers = {
              let locked = jar.lock().expect("cookie jar");
              crate::transport::headers_for(&crate::transport::profile(), &locked, &request)
            };
            let outgoing = crate::http::HttpRequest { method: request.method.clone(), url: request.url.clone(), headers, body: request.body.clone(), context: request.context, kind: request.kind };
            let reply = crate::http::Reply::new(id, request.url.clone(), jar, sender.clone());
            transport.dispatch(outgoing, reply);
          }
        }
      }
      None => {
        let _ = sender.send(Event::Net(id, Err("no network backend".into())));
      }
    }
  });
  host::with(|host| host.pending_network += 1);
}

const MAX_REDIRECTS: usize = 10;

pub fn send_following(request: Request, then: Continuation) {
  follow(request, 0, then);
}

fn follow(request: Request, hop: usize, then: Continuation) {
  let original = request.clone();
  send(
    request,
    Box::new(move |scope, response| {
      if hop < MAX_REDIRECTS {
        if let Ok(ok) = &response {
          if let Some(next) = redirect_request(&original, ok) {
            if same_site(&original.url, &next.url) {
              host::log(format!("redirect {} {} to {}", ok.status, &original.url[..original.url.len().min(80)], &next.url[..next.url.len().min(80)]));
              follow(next, hop + 1, then);
              return;
            }
            host::log(format!("redirect {} {} leaves the site for {}, not followed", ok.status, &original.url[..original.url.len().min(80)], &next.url[..next.url.len().min(80)]));
          }
        }
      }
      then(scope, response)
    }),
  );
}

pub fn same_site(from: &str, to: &str) -> bool {
  let host = |url: &str| url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string));
  match (host(from), host(to)) {
    (Some(from), Some(to)) => from == to || from.ends_with(&format!(".{to}")) || to.ends_with(&format!(".{from}")),
    _ => true,
  }
}

fn redirect_request(original: &Request, response: &Response) -> Option<Request> {
  if !(300..400).contains(&response.status) {
    return None;
  }
  let location = response.header("location")?;
  let url = crate::impls::location::resolve_url(&original.url, location);
  let keep_method = matches!(response.status, 307 | 308);
  Some(Request {
    method: if keep_method { original.method.clone() } else { "GET".into() },
    url,
    headers: original.headers.clone(),
    body: if keep_method { original.body.clone() } else { None },
    context: original.context,
    kind: original.kind,
    referrer: Some(original.url.clone()),
  })
}

fn data_url(url: &str) -> Option<Vec<u8>> {
  let payload = url.strip_prefix("data:")?.split_once(',').map(|(_, payload)| payload.to_string()).unwrap_or_default();
  Some(payload.into_bytes())
}

pub fn sent() -> Vec<(String, String, Option<u16>)> {
  NET.with(|net| net.borrow().sent.iter().map(|sent| (sent.request.method.clone(), sent.request.url.clone(), sent.status)).collect())
}

pub fn pending() -> usize {
  NET.with(|net| net.borrow().pending.len())
}

pub fn take_ready(wait: Option<std::time::Duration>) -> Vec<Event> {
  NET.with(|net| {
    let net = net.borrow();
    let Some(receiver) = net.receiver.as_ref() else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(wait) = wait {
      match receiver.recv_timeout(wait) {
        Ok(item) => out.push(item),
        Err(_) => return out,
      }
    }
    while let Ok(item) = receiver.try_recv() {
      out.push(item);
    }
    out
  })
}

pub fn continuation(id: u64, response: &Result<Response, String>) -> Option<Continuation> {
  let finished = host::with(|host| host.started.elapsed().as_secs_f64() * 1000.0);
  NET.with(|net| {
    let mut net = net.borrow_mut();
    if let Some(index) = net.ids.get(&id).copied() {
      net.sent[index].finished_at = Some(finished);
      if let Ok(response) = response {
        net.sent[index].status = Some(response.status);
        net.sent[index].response_bytes = response.body.len();
        net.sent[index].response = Some(ResponseMeta { status: response.status, headers: response.headers.clone(), protocol: response.protocol.clone(), encoded_size: response.encoded_size, decoded_size: response.body.len() });
        if CAPTURE_ON.with(|flag| flag.get()) && response.body.len() <= 1_000_000 && !matches!(net.sent[index].request.kind, "document" | "script" | "iframe") {
          let sent = &net.sent[index].request;
          CAPTURE.with(|captured| captured.borrow_mut().push(CapturedResponse { method: sent.method.clone(), url: sent.url.clone(), status: response.status, body: String::from_utf8_lossy(&response.body).into_owned() }));
        }
      }
    }
    net.pending.remove(&id)
  })
}
