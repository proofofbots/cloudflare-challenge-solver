use crate::error::Error;
use crate::host::{self, RealmKind};
use crate::impls::interact::Navigated;
use crate::outcome::{Clearance, Exit, Fingerprint, MachineState, Outcome, Verdict};
use crate::session::{self, Session};
use crate::{bindings, drift, geo, identity, impls, machine, net, options::Options, runtime, shape, transport, vendor};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Round {
  status: u16,
  protocol: String,
  url: String,
  headers: Vec<(String, String)>,
  body: Vec<u8>,
  escalated: bool,
  failed: bool,
  unchallenged: bool,
  stopped_at_clearance: bool,
  widget: bool,
  token: Option<String>,
  errors: Vec<String>,
}

enum Pending {
  Fetch,
  Carried { status: u16, url: String, protocol: String, headers: Vec<(String, String)>, body: Vec<u8> },
}

pub fn solve(options: &Options) -> Result<Outcome, Error> {
  let started = Instant::now();
  let target = url::Url::parse(&options.url).map_err(|error| Error::Target(error.to_string()))?;
  let host_name = target.host_str().filter(|host| !host.is_empty()).ok_or_else(|| Error::Target("no host".into()))?.to_string();
  for proxy in options.proxy.iter().chain(&options.secondary_proxy) {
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
  if let Some(language) = machine::profile().and_then(|profile| profile["languages"][0].as_str()) {
    if v8::icu::get_language_tag() != language {
      v8::icu::set_default_locale(language);
    }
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
  let outgoing = match options.transport {
    Some(_) => None,
    None => {
      let mut allowed = vec![host_name.clone()];
      allowed.extend(vendor::all_hosts());
      Some(transport::start(allowed, options.proxy.clone(), options.client.clone(), options.secondary_proxy.clone(), session.clone(), options.request_timeout, options.traffic.clone()))
    }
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
    let challenged = !done.stopped_at_clearance && challenge_page(done.status, &done.headers, &done.body);
    let widget_pending = options.turnstile && !done.widget && !done.stopped_at_clearance && !blocked_page(done.status, &done.headers, &done.body);
    pending = Pending::Carried { status: done.status, url: done.url.clone(), protocol: done.protocol.clone(), headers: done.headers.clone(), body: done.body.clone() };
    last = Some(done);
    if !challenged && !widget_pending {
      break;
    }
    if !challenged {
      host::log(format!("round {} reached the widget page after {:.0} ms", round + 1, started.elapsed().as_secs_f64() * 1000.0));
      continue;
    }
    host::log(format!("round {} ended on another challenge after {:.0} ms", round + 1, started.elapsed().as_secs_f64() * 1000.0));
  }
  let done = last.ok_or_else(|| Error::Unsolved { elapsed: started.elapsed(), script_errors: errors.clone() })?;
  let challenged = challenge_page(done.status, &done.headers, &done.body);
  let blocked = blocked_page(done.status, &done.headers, &done.body);
  let held = clearance(&done.url, &host_name, &session.jar);
  let cleared = if options.turnstile {
    done.token.is_some()
  } else if done.stopped_at_clearance {
    held.cookie("cf_clearance").is_some()
  } else {
    !challenged && !blocked
  };
  let gate = vendor::of_page(&vendor::Page::new(done.status, &done.headers, &done.body)).or_else(|| vendor::of_cookies(&held.cookies));
  let verdict = if blocked {
    Verdict::Blocked
  } else if options.turnstile {
    match (&done.token, done.escalated, done.failed) {
      (Some(_), true, _) => Verdict::Escalated,
      (Some(_), false, _) => Verdict::Passed,
      (None, _, true) => Verdict::Failed,
      (None, _, false) => Verdict::NotCleared,
    }
  } else if !cleared {
    Verdict::NotCleared
  } else if done.unchallenged {
    match gate {
      Some(gate) if gate != vendor::Vendor::Cloudflare => Verdict::Passed,
      _ => Verdict::Unchallenged,
    }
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
    status: done.status,
    protocol: done.protocol.clone(),
    location: done.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("location")).map(|(_, value)| crate::impls::location::resolve_url(&done.url, value)),
    body: String::from_utf8_lossy(&done.body).into_owned(),
    response_headers: done.headers.clone(),
    cleared,
    verdict,
    fingerprint: fingerprint(),
    exit: session.exit().map(|exit| Exit { address: exit.address, colo: exit.colo, country: exit.country }),
    elapsed: started.elapsed(),
    state: state(),
    clearance: held,
    vendor: gate,
    script_errors: errors,
    turnstile: done.token.clone(),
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
  if session.exit().is_none() {
    net::send(trace_request(), Box::new(|_scope, response| {
      if let Ok(response) = response {
        transport::record_exit(&String::from_utf8_lossy(&response.body));
      }
    }));
  }
  let deadline = Instant::now() + options.wait;
  let (page, page_status) = match pending {
    Pending::Carried { status, url, protocol, headers, body } => (net::Response { status: 0, headers, body, url, protocol, encoded_size: 0 }, status),
    Pending::Fetch if options.widget.is_some() => {
      let widget = options.widget.as_ref().expect("widget");
      host::log(format!("serving widget page for sitekey {} at {}", widget.sitekey, options.url));
      let body = widget.page().into_bytes();
      let headers = vec![("content-type".to_string(), "text/html; charset=utf-8".to_string()), ("content-length".to_string(), body.len().to_string())];
      (net::Response { status: 200, encoded_size: body.len(), headers, body, url: options.url.clone(), protocol: "h2".into() }, 200)
    }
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
      if !options.turnstile && !challenge_page(response.status, &response.headers, &response.body) {
        return Ok(Round { status: response.status, protocol: response.protocol, url: response.url, headers: response.headers, body: response.body, escalated: false, failed: false, unchallenged: true, stopped_at_clearance: false, widget: false, token: None, errors: Vec::new() });
      }
      let status = response.status;
      (response, status)
    }
  };
  let widget = options.turnstile && !challenge_page(page_status, &page.headers, &page.body);
  if widget && blocked_page(page_status, &page.headers, &page.body) {
    return Ok(Round { status: page_status, protocol: page.protocol, url: page.url, headers: page.headers, body: page.body, escalated: false, failed: false, unchallenged: false, stopped_at_clearance: false, widget, token: None, errors: Vec::new() });
  }
  let html = String::from_utf8_lossy(&page.body).into_owned();
  let clearance_host = url::Url::parse(&page.url).ok().and_then(|url| url.host_str().map(str::to_string)).unwrap_or_default();
  let jar = session.jar.clone();
  let has_clearance = move || jar.lock().map(|jar| jar.cookies.get(&clearance_host).is_some_and(|cookies| cookies.iter().any(|(name, _)| name == "cf_clearance"))).unwrap_or(false);
  let stop_early = |has: &dyn Fn() -> bool| (options.stop_at_clearance && has()) || (widget && impls::trace::turnstile_token().is_some());
  impls::policy::stage_headers(&page.headers);
  let realm = impls::window::create_realm(scope, RealmKind::Page, &page.url, None, None, "page");
  host::set_nav_start(realm, 0.0);
  impls::performance::document_response(realm, &page);
  impls::scripts::load_document(scope, realm, &html);
  stop_if_halted(started)?;
  let mut clicked = false;
  let mut executed = !widget;
  let idle_widget = || impls::trace::since_first("init").is_some_and(|age| age >= WIDGET_IDLE_MS) && !impls::trace::has_message("execute");
  loop {
    runtime::run_until(scope, deadline, || (!clicked && impls::trace::has_message("interactiveBegin")) || impls::interact::navigation_done().is_some() || stop_early(&has_clearance) || (!executed && idle_widget()));
    stop_if_halted(started)?;
    if !executed && idle_widget() && !stop_early(&has_clearance) {
      executed = true;
      impls::interact::execute_turnstile(realm);
      continue;
    }
    if !clicked && impls::trace::has_message("interactiveBegin") && impls::interact::navigation_done().is_none() && !stop_early(&has_clearance) {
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
  if widget {
    let token = impls::trace::turnstile_token();
    host::log(match &token {
      Some(token) => format!("turnstile token {} chars at {:.0} ms", token.len(), started.elapsed().as_secs_f64() * 1000.0),
      None => format!("turnstile no token after {:.0} ms", started.elapsed().as_secs_f64() * 1000.0),
    });
    return Ok(Round { status: page_status, protocol: page.protocol.clone(), url: page.url.clone(), headers: page.headers.clone(), body: page.body.clone(), escalated, failed, unchallenged: false, stopped_at_clearance: false, widget, token, errors });
  }
  if impls::interact::navigation_done().is_none() && stop_early(&has_clearance) {
    return Ok(Round { status: 0, protocol: String::new(), url: page.url.clone(), headers: Vec::new(), body: Vec::new(), escalated, failed, unchallenged: false, stopped_at_clearance: true, widget, token: None, errors });
  }
  let Some(Navigated { status, protocol, url, headers, body }) = impls::interact::navigation_done() else {
    return Err(Error::Unsolved { elapsed: started.elapsed(), script_errors: errors });
  };
  Ok(Round { status, protocol, url, headers, body, escalated, failed, unchallenged: false, stopped_at_clearance: false, widget, token: None, errors })
}

fn challenge_page(status: u16, headers: &[(String, String)], body: &[u8]) -> bool {
  vendor::challenge_page(&vendor::Page::new(status, headers, body)).is_some()
}

fn blocked_page(status: u16, headers: &[(String, String)], body: &[u8]) -> bool {
  vendor::blocked_page(&vendor::Page::new(status, headers, body)).is_some()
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

const WIDGET_IDLE_MS: f64 = 600.0;

const HEAP_GRACE_BYTES: usize = 32 << 20;

pub(crate) fn heap_limit_mb() -> usize {
  std::env::var("CF_HEAP_MB").ok().and_then(|value| value.parse::<usize>().ok()).unwrap_or(512)
}

pub(crate) fn new_isolate() -> v8::OwnedIsolate {
  isolate_with_heap(heap_limit_mb())
}

fn isolate_with_heap(heap_mb: usize) -> v8::OwnedIsolate {
  let mut isolate = v8::Isolate::new(v8::CreateParams::default().heap_limits(2 << 20, heap_mb << 20));
  isolate.set_wasm_streaming_callback(impls::scripts::stream_module);
  isolate.date_time_configuration_change_notification(v8::TimeZoneDetection::Skip);
  let handle = Box::new(isolate.thread_safe_handle());
  let data = &*handle as *const v8::IsolateHandle as *mut std::ffi::c_void;
  isolate.set_slot(handle);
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

const DEFAULT_V8_FLAGS: &str = "--no-turbofan --single-threaded-gc --min-semi-space-size=32 --max-semi-space-size=32 --initial-old-space-size=128 --js-iterator-includes --js-iterator-join --js-joint-iteration";

fn initialise_engine(flags: Option<&str>) {
  static READY: std::sync::OnceLock<()> = std::sync::OnceLock::new();
  READY.get_or_init(|| {
    v8::V8::set_flags_from_string("--no-freeze-flags-after-init");
    v8::V8::set_flags_from_string(DEFAULT_V8_FLAGS);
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
  bindings::missing_report();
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
  #[cfg_attr(not(target_os = "linux"), ignore = "needs the ICU createDefault link wrap from build.rs")]
  fn concurrent_sessions_keep_their_own_time_zone() {
    initialise_engine(None);
    assert!(session::zone::per_thread(), "test binary must link with the createDefault wrap");
    let zones = ["Europe/Brussels", "Europe/Berlin", "Europe/Lisbon", "America/New_York"];
    let barrier = Arc::new(Barrier::new(zones.len()));
    let handles: Vec<_> = zones.iter().map(|zone| observe(zone, barrier.clone())).collect();
    let expected = [
      ("Europe/Brussels", "-60", "GMT+0200 (Central European Summer Time)", "13"),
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
