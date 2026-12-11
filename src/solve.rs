use crate::error::Error;
use crate::host::{self, RealmKind};
use crate::impls::interact::Navigated;
use crate::outcome::{Clearance, Exit, Fingerprint, MachineState, Outcome, Verdict};
use crate::session::{self, Session};
use crate::{bindings, drift, geo, identity, impls, machine, net, options::Options, runtime, shape, transport};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Round {
  eval_result: Option<String>,
  stream_url: Option<String>,
  turnstile_token: Option<String>,
  captured: Vec<net::CapturedResponse>,
  status: u16,
  protocol: String,
  url: String,
  headers: Vec<(String, String)>,
  body: Vec<u8>,
  escalated: bool,
  failed: bool,
  unchallenged: bool,
  errors: Vec<String>,
}

enum Pending {
  Fetch,
  Carried { url: String, protocol: String, headers: Vec<(String, String)>, body: Vec<u8> },
}

pub fn solve(options: &Options) -> Result<Outcome, Error> {
  let started = Instant::now();
  let target = url::Url::parse(&options.url).map_err(|error| Error::Target(error.to_string()))?;
  let host_name = target.host_str().filter(|host| !host.is_empty()).ok_or_else(|| Error::Target("no host".into()))?.to_string();
  if let Some(proxy) = &options.proxy {
    transport::check_proxy(proxy).map_err(Error::Proxy)?;
  }
  let machine = machine::load(options.machine.as_deref());
  machine::enter(machine);
  let seed = options.seed.unwrap_or_else(drift::profile_seed);
  let country = resolve_country(options)?;
  let zone = country
    .as_deref()
    .and_then(geo::time_zone)
    .map(str::to_string)
    .or_else(|| machine.value("timeZone").and_then(|zone| zone.as_str()).map(str::to_string));
  if let Some(zone) = &zone {
    session::zone::claim(zone).map_err(Error::Machine)?;
  }
  let identity = options.synthetic.then(|| identity::synthesise(seed, options.allow_gpu_swap, zone.as_deref())).flatten();
  session::enter(Session::on_machine(seed, identity, machine, zone));
  let session = session::current();
  if let Some(cancel) = &options.cancel {
    session.set_cancel(cancel.clone());
  }
  if let Some(identity) = session.identity.as_ref() {
    host::log(format!("identity {} {} cores {} GB {}x{} @{}x {} {:?}", identity.gpu, identity.cores, identity.memory, identity.screen.0, identity.screen.1, identity.device_pixel_ratio, identity.time_zone, identity.languages));
  }
  initialise_engine(options.v8_flags.as_deref());
  // Embedded mode (local patch, see VENDORED.md): route player hosts through
  // curl and Cloudflare hosts through wreq (see transport::HybridTransport).
  let mut hybrid_options;
  let options = if options.embedded && options.transport.is_none() {
    let mut owned = options.clone();
    owned.transport = Some(Arc::new(transport::HybridTransport::new(options.proxy.clone())));
    hybrid_options = owned;
    &hybrid_options
  } else {
    options
  };
  let outgoing = match options.transport {
    Some(_) => None,
    None => Some(transport::start(if options.embedded { vec!["*".into(), host_name.clone(), "challenges.cloudflare.com".into()] } else { vec![host_name.clone(), "challenges.cloudflare.com".into()] }, options.proxy.clone(), session.clone(), options.request_timeout, options.traffic.clone())),
  };
  let mut pending = Pending::Fetch;
  let mut escalated = false;
  let mut failed = false;
  let mut errors: Vec<String> = Vec::new();
  let mut last: Option<Round> = None;
  for round in 0..options.max_rounds.max(1) {
    let done = in_thread(&session, options, &outgoing, pending, started)?;
    escalated |= done.escalated;
    failed |= done.failed;
    errors.extend(done.errors.clone());
    let challenged = challenge_page(done.status, &done.headers, &done.body);
    pending = Pending::Carried { url: done.url.clone(), protocol: done.protocol.clone(), headers: done.headers.clone(), body: done.body.clone() };
    last = Some(done);
    if !challenged {
      break;
    }
    host::log(format!("round {} ended on another challenge after {:.0} ms", round + 1, started.elapsed().as_secs_f64() * 1000.0));
  }
  let done = last.ok_or_else(|| Error::Unsolved { elapsed: started.elapsed(), script_errors: errors.clone() })?;
  let challenged = challenge_page(done.status, &done.headers, &done.body);
  let blocked = blocked_page(done.status, &done.headers, &done.body);
  let cleared = !challenged && !blocked;
  let verdict = if blocked {
    Verdict::Blocked
  } else if !cleared {
    Verdict::NotCleared
  } else if done.unchallenged {
    Verdict::Unchallenged
  } else if escalated {
    Verdict::Escalated
  } else if failed {
    Verdict::Failed
  } else if cleared {
    Verdict::Passed
  } else {
    Verdict::NotCleared
  };
  Ok(Outcome {
    eval_result: done.eval_result.clone(),
    stream_url: done.stream_url.clone(),
    turnstile_token: done.turnstile_token.clone(),
    captured: done.captured.clone(),
    status: done.status,
    protocol: done.protocol.clone(),
    location: done.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("location")).map(|(_, value)| crate::impls::location::resolve_url(&done.url, value)),
    body: String::from_utf8_lossy(&done.body).into_owned(),
    cleared,
    verdict,
    fingerprint: fingerprint(),
    exit: session.exit().map(|exit| Exit { address: exit.address, colo: exit.colo, country: exit.country }),
    elapsed: started.elapsed(),
    state: state(),
    clearance: clearance(&done.url, &host_name, &session.jar),
    script_errors: errors,
  })
}

fn in_thread(session: &Arc<Session>, options: &Options, outgoing: &Option<transport::Outgoing>, pending: Pending, started: Instant) -> Result<Round, Error> {
  std::thread::scope(|threads| {
    let handle = std::thread::Builder::new()
      .name("cf-round".into())
      .stack_size(16 * 1024 * 1024)
      .spawn_scoped(threads, || {
        session::enter(session.clone());
        round(options, outgoing, pending, started)
      })
      .expect("round thread");
    handle.join().unwrap_or_else(|_| Err(Error::Unsolved { elapsed: started.elapsed(), script_errors: vec!["round thread panicked".into()] }))
  })
}

fn round(options: &Options, outgoing: &Option<transport::Outgoing>, pending: Pending, started: Instant) -> Result<Round, Error> {
  let session = session::current();
  impls::scripts::set_module_enabled(options.embedded);
  let isolate = &mut new_isolate();
  isolate.set_microtasks_policy(v8::MicrotasksPolicy::Auto);
  isolate.set_modify_code_generation_from_strings_callback(impls::trusted_types::modify_code_generation);
  v8::scope!(let scope, isolate);
  let bootstrap = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, bootstrap);
  impls::document::prepare_undetectable(scope);
  shape::shape();
  net::response_sender_new();
  match (&options.transport, outgoing) {
    (Some(custom), _) => net::install(net::Backend::Custom(custom.clone(), session.jar.clone())),
    (None, Some(outgoing)) => net::install(net::Backend::Live(outgoing.clone())),
    (None, None) => return Err(Error::Document("no network backend".into())),
  }
  // Embedded mode (local patch, see VENDORED.md): record page responses and
  // load same-site player frames so an in-page Turnstile widget can run.
  net::set_capture(options.embedded);
  impls::frames::set_embedded(options.embedded);
  impls::scripts::set_module_proxy(options.proxy.clone());
  impls::scripts::set_dynamic_import_enabled(options.embedded);
  if session.exit().is_none() {
    net::send(trace_request(), Box::new(|_scope, response| {
      if let Ok(response) = response {
        transport::record_exit(&String::from_utf8_lossy(&response.body));
      }
    }));
  }
  let deadline = Instant::now() + options.wait;
  let page = match pending {
    Pending::Carried { url, protocol, headers, body } => net::Response { status: 0, headers, body, url, protocol, encoded_size: 0 },
    Pending::Fetch => {
      let slot: Rc<RefCell<Option<Result<net::Response, String>>>> = Default::default();
      let document = slot.clone();
      net::send_following(document_request(&options.url), Box::new(move |_scope, response| {
        *document.borrow_mut() = Some(response);
      }));
      let document_deadline = options.document_wait.map_or(deadline, |wait| deadline.min(Instant::now() + wait));
      runtime::run_until(scope, document_deadline, || slot.borrow().is_some());
      stop_if_halted(started)?;
      let response = match slot.borrow_mut().take() {
        Some(Ok(response)) => response,
        Some(Err(reason)) => return Err(Error::Document(reason)),
        None => return Err(Error::Document(format!("no response within {:.0} ms", started.elapsed().as_secs_f64() * 1000.0))),
      };
      host::log(format!("document {} {} bytes at {:.0} ms", response.status, response.body.len(), started.elapsed().as_secs_f64() * 1000.0));
      if !challenge_page(response.status, &response.headers, &response.body) && !options.embedded {
        return Ok(Round { eval_result: None, stream_url: None, turnstile_token: None, captured: Vec::new(), status: response.status, protocol: response.protocol, url: response.url, headers: response.headers, body: response.body, escalated: false, failed: false, unchallenged: true, errors: Vec::new() });
      }
      response
    }
  };
  let html = String::from_utf8_lossy(&page.body).into_owned();
  let realm = impls::window::create_realm(scope, RealmKind::Page, &page.url, None, None, "page");
  host::set_nav_start(realm, 0.0);
  impls::performance::document_response(realm, &page);
  impls::scripts::load_document(scope, realm, &html);
  stop_if_halted(started)?;
  let page_challenge = challenge_page(page.status, &page.headers, &page.body);
  if options.embedded && !page_challenge {
    if let Some(script) = &options.eval_script {
      let eval_url = host::with(|host| host.realms[realm as usize].url.clone());
      host::run_script(scope, realm, script, &eval_url, 0, 0);
    }
    let (navigated, mut turnstile_token, stream_url, _, completed, eval_result) = embedded_loop(scope, realm, deadline, started, options.eval_script.is_some())?;
    if turnstile_token.is_none() {
      turnstile_token = impls::interact::turnstile_token(realm);
    }
    if navigated.is_none() && turnstile_token.is_none() && stream_url.is_none() && eval_result.is_none() && !completed {
      let errors = host::with(|host| host.errors.clone());
      return Err(Error::Unsolved { elapsed: started.elapsed(), script_errors: errors });
    }
    let errors = host::with(|host| host.errors.clone());
    let captured = net::take_captured();
    let escalated = impls::trace::has_message("interactiveBegin");
    let failed = impls::trace::has_message("fail");
    return Ok(match navigated {
      Some(Navigated { status, protocol, url, headers, body }) => Round { eval_result, stream_url, turnstile_token, captured, status, protocol, url, headers, body, escalated, failed, unchallenged: false, errors },
      None => Round { eval_result, stream_url, turnstile_token, captured, status: page.status, protocol: page.protocol.clone(), url: page.url.clone(), headers: page.headers.clone(), body: page.body.clone(), escalated, failed, unchallenged: false, errors },
    });
  }
  let mut clicked = false;
  loop {
    runtime::run_until(scope, deadline, || (!clicked && impls::trace::has_message("interactiveBegin")) || impls::interact::navigation_done().is_some());
    stop_if_halted(started)?;
    if !clicked && impls::trace::has_message("interactiveBegin") && impls::interact::navigation_done().is_none() {
      clicked = true;
      let context = host::context_of(scope, realm);
      let scope = &mut v8::ContextScope::new(scope, context);
      impls::interact::click_checkbox(scope);
      continue;
    }
    break;
  }
  stop_if_halted(started)?;
  log_timings(started);
  let errors = host::with(|host| host.errors.clone());
  let escalated = impls::trace::has_message("interactiveBegin");
  let failed = impls::trace::has_message("fail");
  let Some(Navigated { status, protocol, url, headers, body }) = impls::interact::navigation_done() else {
    return Err(Error::Unsolved { elapsed: started.elapsed(), script_errors: errors });
  };
  let turnstile_token = impls::interact::turnstile_token(realm);
  let captured = net::take_captured();
  Ok(Round { eval_result: None, stream_url: None, turnstile_token, captured, status, protocol, url, headers, body, escalated, failed, unchallenged: false, errors })
}

/// Embedded mode (local patch, see VENDORED.md): drive a normal page until
/// its Turnstile widget completes (token appears or the page navigates, e.g.
/// the callback submits a form) or the deadline passes. The widget iframe is
/// a Frame realm like on a challenge page, so the same checkbox click works.
fn embedded_loop<'s>(scope: &mut v8::PinScope<'s, '_>, realm: crate::dom::RealmId, deadline: Instant, started: Instant, eval_enabled: bool) -> Result<(Option<Navigated>, Option<String>, Option<String>, bool, bool, Option<String>), Error> {
  let mut clicked = false;
  let mut token: Option<String> = None;
  let mut stream_url: Option<String> = None;
  let mut eval_result: Option<String> = None;
  let mut token_at: Option<Instant> = None;
  let realm_url = host::with(|host| host.realms[realm as usize].url.clone());
  loop {
    stop_if_halted(started)?;
    if let Some(navigated) = impls::interact::navigation_done() {
      return Ok((Some(navigated), token, stream_url, clicked, token_at.is_some(), eval_result));
    }
    if eval_enabled && eval_result.is_none() {
      if let Some(value) = host::run_script(scope, realm, "typeof window.__cfEvalResult === 'string' ? window.__cfEvalResult : null", &realm_url, 0, 0) {
        if !value.is_null_or_undefined() {
          eval_result = Some(value.to_rust_string_lossy(scope));
          host::log(format!("embedded eval result captured ({} chars)", eval_result.as_ref().map(|text| text.len()).unwrap_or(0)));
          if token_at.is_none() {
            token_at = Some(Instant::now());
          }
        }
      }
    }
    if token.is_none() {
      token = impls::interact::turnstile_token(realm);
      if token.is_some() && token_at.is_none() {
        token_at = Some(Instant::now());
        host::log("embedded turnstile token captured");
      }
    }
    // Some player variants ship the signed stream URL in the page config
    // (`_econfig`) instead of gating it behind the widget callback.
    if stream_url.is_none() {
      stream_url = read_stream_url(scope, realm);
      if stream_url.is_some() && token_at.is_none() {
        token_at = Some(Instant::now());
        host::log("embedded stream_url read from page config");
      }
    }
    // The widget's own callback may never write a token input (explicit
    // rendering): the page's follow-up response is the completion signal.
    if token_at.is_none() && (net::captured_has("\"ticket\"") || net::captured_has("stream_url")) {
      token_at = Some(Instant::now());
      host::log("embedded completion response captured");
    }
    if let Some(at) = token_at {
      if at.elapsed() >= std::time::Duration::from_secs(3) {
        return Ok((None, token, stream_url, clicked, true, eval_result));
      }
    }
    if Instant::now() >= deadline {
      return Ok((impls::interact::navigation_done(), token, stream_url, clicked, token_at.is_some(), eval_result));
    }
    let slice = (Instant::now() + std::time::Duration::from_millis(500)).min(deadline);
    runtime::run_until(scope, slice, || impls::interact::navigation_done().is_some());
    if !clicked && (impls::trace::has_message("interactiveBegin") || impls::interact::widget_checkbox_ready()) {
      let context = host::context_of(scope, realm);
      let scope = &mut v8::ContextScope::new(scope, context);
      clicked = impls::interact::click_checkbox(scope);
      if clicked {
        host::log("embedded widget checkbox clicked");
      }
    }
    std::thread::sleep(std::time::Duration::from_millis(10));
  }
}

/// Embedded mode (local patch): read `window._econfig` from the page or any
/// frame realm, decode it in-page (same scheme as the player pages use),
/// and return the signed stream URL it carries, if any.
fn read_stream_url<'s>(scope: &mut v8::PinScope<'s, '_>, page: crate::dom::RealmId) -> Option<String> {
  const DECODE: &str = "(() => { try { const val = window._econfig; if (!val) return null; const b64 = s => { s = s.replace(/-/g, '+').replace(/_/g, '/'); while (s.length % 4) s += '='; return atob(s); }; const d = b64(val); const n = Math.ceil(d.length / 4); const parts = []; let o = 0; for (let i = 0; i < 4; i++) { const p = d.slice(o, o + n); o += n; parts.push(p.slice(0, 3) + p.slice(4)); } const order = [2, 0, 3, 1]; const out = ['', '', '', '']; for (let i = 0; i < 4; i++) out[order[i]] = b64(parts[i]); return atob(out.join('')); } catch (e) { return null; } })()";
  let realms: Vec<crate::dom::RealmId> = host::with(|host| {
    let mut realms = vec![page];
    realms.extend(host.realms.iter().enumerate().filter(|(_, realm)| !realm.closed).map(|(index, _)| index as crate::dom::RealmId));
    realms
  });
  for realm in realms {
    let context = host::context_of(scope, realm);
    let scope = &mut v8::ContextScope::new(scope, context);
    let source = crate::bindings::v8_str(scope, DECODE);
    let Some(value) = v8::Script::compile(scope, source, None).and_then(|script| script.run(scope)) else { continue };
    if value.is_null_or_undefined() {
      continue;
    }
    let text = value.to_rust_string_lossy(scope);
    let Ok(config) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
    if let Some(url) = config.get("stream_url_nop2p").and_then(|value| value.as_str()).filter(|value| !value.is_empty()).or_else(|| config.get("stream_url").and_then(|value| value.as_str()).filter(|value| !value.is_empty())) {
      return Some(url.to_string());
    }
  }
  None
}

fn challenge_page(status: u16, headers: &[(String, String)], body: &[u8]) -> bool {
  let mitigated = headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("cf-mitigated") && value.eq_ignore_ascii_case("challenge"));
  mitigated || (matches!(status, 0 | 403 | 503) && contains(body, b"cf_chl_opt"))
}

fn blocked_page(status: u16, headers: &[(String, String)], body: &[u8]) -> bool {
  let mitigated = headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("cf-mitigated") && value.eq_ignore_ascii_case("block"));
  let marks: [&[u8]; 3] = [b"Attention Required! | Cloudflare", b"Sorry, you have been blocked", b"error code: 1020"];
  mitigated || (matches!(status, 403 | 503) && marks.iter().any(|mark| contains(body, mark)))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
  haystack.windows(needle.len()).any(|window| window == needle)
}

fn resolve_country(options: &Options) -> Result<Option<String>, Error> {
  if let Some(country) = &options.country {
    geo::time_zone(country).ok_or_else(|| Error::Country(country.clone()))?;
    return Ok(Some(country.clone()));
  }
  if options.detect_country {
    let exit = transport::probe_exit(options.proxy.as_deref()).map_err(Error::Document)?;
    host::log(format!("exit {} ({}) before solve", exit.country, exit.colo));
    if geo::time_zone(&exit.country).is_some() {
      return Ok(Some(exit.country));
    }
  }
  Ok(None)
}

const HEAP_GRACE_BYTES: usize = 32 << 20;

pub(crate) fn heap_limit_mb() -> usize {
  std::env::var("CF_HEAP_MB").ok().and_then(|value| value.parse::<usize>().ok()).unwrap_or(192)
}

pub(crate) fn new_isolate() -> v8::OwnedIsolate {
  isolate_with_heap(heap_limit_mb())
}

// Without the callback V8 aborts the whole process at the limit, killing every concurrent solve.
fn isolate_with_heap(heap_mb: usize) -> v8::OwnedIsolate {
  let mut isolate = v8::Isolate::new(v8::CreateParams::default().heap_limits(2 << 20, heap_mb << 20));
  isolate.date_time_configuration_change_notification(v8::TimeZoneDetection::Skip);
  let handle = Box::new(isolate.thread_safe_handle());
  let data = &*handle as *const v8::IsolateHandle as *mut std::ffi::c_void;
  isolate.set_slot(handle);
  if crate::impls::scripts::module_enabled() {
    isolate.set_host_import_module_dynamically_callback(crate::impls::scripts::dynamic_import_callback);
  }
  isolate.add_near_heap_limit_callback(near_heap_limit, data);
  isolate
}

unsafe extern "C" fn near_heap_limit(data: *mut std::ffi::c_void, current_heap_limit: usize, _initial_heap_limit: usize) -> usize {
  let handle = unsafe { &*(data as *const v8::IsolateHandle) };
  handle.terminate_execution();
  if let Some(session) = session::try_current() {
    session.halt(session::Halt::HeapExhausted);
  }
  current_heap_limit + HEAP_GRACE_BYTES
}

fn stop_if_halted(started: Instant) -> Result<(), Error> {
  match session::current().halted() {
    None => Ok(()),
    Some(session::Halt::HeapExhausted) => Err(Error::HeapExhausted { limit_mb: heap_limit_mb(), elapsed: started.elapsed() }),
    Some(session::Halt::Cancelled) => Err(Error::Cancelled { elapsed: started.elapsed() }),
    Some(session::Halt::NetworkStalled { host, limit }) => Err(Error::NetworkStalled { host, limit, elapsed: started.elapsed() }),
  }
}

fn initialise_engine(flags: Option<&str>) {
  static READY: std::sync::OnceLock<()> = std::sync::OnceLock::new();
  READY.get_or_init(|| {
    v8::V8::set_flags_from_string("--no-freeze-flags-after-init");
    if let Some(flags) = flags {
      v8::V8::set_flags_from_string(flags);
    }
    let platform = v8::new_default_platform(0, false).make_shared();
    let _ = runtime::PLATFORM.set(platform.clone());
    v8::V8::initialize_platform(platform);
    v8::V8::initialize();
  });
}

fn trace_request() -> net::Request {
  net::Request { method: "GET".into(), url: transport::TRACE_URL.into(), headers: Vec::new(), body: None, context: "warmup", kind: "other", referrer: None }
}

fn document_request(url: &str) -> net::Request {
  net::Request { method: "GET".into(), url: url.to_string(), headers: Vec::new(), body: None, context: "page", kind: "document", referrer: None }
}

fn log_timings(started: Instant) {
  let total = started.elapsed().as_secs_f64() * 1000.0;
  let (waiting_network, waiting_timers) = runtime::idle_totals();
  host::log(format!("main thread: waited {waiting_network:.0} ms on network or workers, {waiting_timers:.0} ms on timers only, busy {:.0} ms", total - waiting_network - waiting_timers));
  for row in host::js_time_report().iter().take(12) {
    host::log(format!("js time {row}"));
  }
  bindings::profile_report();
}

fn clearance(url: &str, host_name: &str, jar: &Arc<Mutex<transport::Jar>>) -> Clearance {
  let profile = transport::profile();
  let request = net::Request { method: "GET".into(), url: url.to_string(), headers: Vec::new(), body: None, context: "page", kind: "document", referrer: None };
  let locked = jar.lock().expect("cookie jar");
  Clearance {
    url: url.to_string(),
    host: host_name.to_string(),
    cookies: locked.cookies.get(host_name).cloned().unwrap_or_default(),
    headers: transport::headers_for(&profile, &locked, &request),
    user_agent: profile.user_agent.clone(),
    exit_address: session::current().exit().map(|exit| exit.address),
  }
}

fn state() -> MachineState {
  MachineState { seed: drift::seed(), battery: drift::battery(), connection: drift::connection(), storage_quota: drift::storage_quota() }
}

fn fingerprint() -> Fingerprint {
  let profile = impls::navigator::profile();
  let gpu = identity::active_gpu().unwrap_or_else(|| "unknown".into());
  let chrome = profile.user_agent.split("Chrome/").nth(1).and_then(|rest| rest.split('.').next()).unwrap_or("?").to_string();
  Fingerprint {
    machine: machine::name(),
    platform: profile.platform.clone(),
    chrome,
    gpu,
    cores: profile.hardware_concurrency as f64,
    memory: profile.device_memory,
    screen: (profile.screen[0], profile.screen[1]),
    device_pixel_ratio: machine::window("devicePixelRatio", 1.0),
    tls: transport::TLS_PROFILE,
  }
}

#[cfg(test)]
mod tests {
  use super::{initialise_engine, isolate_with_heap, new_isolate};
  use crate::session::{self, Session};
  use std::sync::{Arc, Barrier};

  const PROBE: &str = "[Intl.DateTimeFormat().resolvedOptions().timeZone, new Date(Date.UTC(2026, 0, 15)).getTimezoneOffset(), new Date(Date.UTC(2026, 6, 15)).toString(), new Date(Date.UTC(2026, 0, 15, 12)).toLocaleTimeString('en-GB', { hour: '2-digit' })].join('|')";

  fn observe(zone: &'static str, barrier: Arc<Barrier>) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
      session::enter(Session::on_machine(1, None, crate::machine::default_machine(), Some(zone.into())));
      let isolate = &mut new_isolate();
      v8::scope!(let scope, isolate);
      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      let mut seen = Vec::new();
      for _ in 0..50 {
        barrier.wait();
        let source = v8::String::new(scope, PROBE).expect("source");
        let script = v8::Script::compile(scope, source, None).expect("compile");
        seen.push(script.run(scope).expect("run").to_rust_string_lossy(scope));
      }
      seen
    })
  }

  #[test]
  fn heap_limit_stops_only_its_own_session() {
    initialise_engine(None);
    let runaway = std::thread::spawn(|| {
      session::enter(Session::new(7, None));
      let isolate = &mut isolate_with_heap(16);
      v8::scope!(let scope, isolate);
      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      let source = v8::String::new(scope, "const kept = []; for (;;) kept.push(new Array(4096).fill(kept.length));").expect("source");
      let script = v8::Script::compile(scope, source, None).expect("compile");
      (script.run(scope).is_none(), session::current_halted())
    });
    let (stopped, flagged) = runaway.join().expect("runaway thread");
    assert!(stopped, "runaway script kept running");
    assert!(flagged, "session not marked heap exhausted");
    std::thread::spawn(|| {
      session::enter(Session::new(8, None));
      let isolate = &mut new_isolate();
      v8::scope!(let scope, isolate);
      let context = v8::Context::new(scope, Default::default());
      let scope = &mut v8::ContextScope::new(scope, context);
      let source = v8::String::new(scope, "6 * 7").expect("source");
      let script = v8::Script::compile(scope, source, None).expect("compile");
      assert_eq!(script.run(scope).expect("run").to_rust_string_lossy(scope), "42");
      assert!(!session::current_halted());
    })
    .join()
    .expect("healthy thread");
  }

  #[test]
  fn concurrent_sessions_keep_their_own_time_zone() {
    initialise_engine(None);
    assert!(session::zone::per_thread(), "test binary must link with the createDefault wrap");
    let zones = ["Europe/Tallinn", "Europe/Berlin", "Europe/Lisbon", "America/New_York"];
    let barrier = Arc::new(Barrier::new(zones.len()));
    let handles: Vec<_> = zones.iter().map(|zone| observe(zone, barrier.clone())).collect();
    let expected = [
      ("Europe/Tallinn", "-120", "GMT+0300 (Eastern European Summer Time)", "14"),
      ("Europe/Berlin", "-60", "GMT+0200 (Central European Summer Time)", "13"),
      ("Europe/Lisbon", "0", "GMT+0100 (Western European Summer Time)", "12"),
      ("America/New_York", "300", "GMT-0400 (Eastern Daylight Time)", "07"),
    ];
    for (handle, (zone, offset, summer, hour)) in handles.into_iter().zip(expected) {
      for line in handle.join().expect("thread") {
        let parts: Vec<&str> = line.split('|').collect();
        assert_eq!(parts[0], zone, "{line}");
        assert_eq!(parts[1], offset, "{line}");
        assert!(parts[2].ends_with(summer), "{line}");
        assert_eq!(parts[3], hour, "{line}");
      }
    }
  }
}
