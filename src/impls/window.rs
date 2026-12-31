use super::util::*;
use crate::bindings::{self, v8_str, Kind, Throw};
use crate::dom::{NodeId, ObjId, RealmId};
use crate::h;
use crate::host::{self, with, Backing, EventData, Realm, RealmKind, Timer};
use crate::impls::Entry;
use std::collections::HashMap;
use std::time::Instant;

pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36";

pub fn origin_of(url: &str) -> String {
  if let Some(rest) = url.split_once("://") {
    let host = rest.1.split(['/', '?', '#']).next().unwrap_or("");
    return format!("{}://{}", rest.0, host);
  }
  "null".to_string()
}

pub fn create_realm<'s>(scope: &mut v8::PinScope<'s, '_>, kind: RealmKind, url: &str, parent: Option<RealmId>, frame_element: Option<NodeId>, label: &'static str) -> RealmId {
  let started = host::host_now();
  let realm = create_realm_inner(scope, kind, url, parent, frame_element, label);
  host::log(format!("{started:8.1} realm {realm} {label} created in {:.1} ms", host::host_now() - started));
  realm
}

fn create_realm_inner<'s>(scope: &mut v8::PinScope<'s, '_>, kind: RealmKind, url: &str, parent: Option<RealmId>, frame_element: Option<NodeId>, label: &'static str) -> RealmId {
  let window_iface = bindings::iface_id("Window").expect("Window interface");
  let window_template = bindings::template(scope, window_iface);
  let global_template = window_template.instance_template(scope);
  let context = v8::Context::new(scope, v8::ContextOptions { global_template: Some(global_template), ..Default::default() });
  let realm = with(|host| host.realms.len() as RealmId);
  let origin = if url == "about:blank" { parent.map(|parent| with(|host| host.realms[parent as usize].origin.clone())).unwrap_or_else(|| "null".into()) } else { origin_of(url) };
  let doc = host::dom_mut(|dom| dom.create_document(Some(realm), url, true));
  let window = host::add_object(Backing::Window(realm), realm);
  let global_context = v8::Global::new(scope, context);
  let time_origin = host::now_epoch_ms();
  let nav_start = host::host_now();
  with(|host| {
    host.realms.push(Realm { context: global_context, doc, window, kind, url: url.to_string(), origin, parent, frame_element, cross_origin_parent: false, time_origin, started: Instant::now(), nav_start, singletons: HashMap::new(), name: String::new(), closed: false, label, storage: HashMap::new(), cookies: Vec::new(), referrer: String::new() });
  });
  let scope = &mut v8::ContextScope::new(scope, context);
  let token = security_token(scope, &with(|host| host.realms[realm as usize].origin.clone()));
  context.set_security_token(token);
  context.set_allow_generation_from_strings(false);
  let global = context.global(scope);
  let field = v8::Integer::new(scope, window as i32);
  if global.internal_field_count() > 0 {
    global.set_internal_field(0, field.into());
  }
  let global_handle = v8::Global::new(scope, global);
  with(|host| host.objects[window as usize].wrapper = Some(global_handle));
  let event_target = bindings::iface_id("EventTarget").unwrap();
  let event_target_function = bindings::interface_object(scope, event_target).unwrap();
  let prototype_key = v8_str(scope, "prototype");
  let event_target_prototype = event_target_function.get(scope, prototype_key.into()).unwrap();
  let window_properties = v8::Object::new(scope);
  window_properties.set_prototype(scope, event_target_prototype);
  let tag_key = v8::Symbol::get_to_string_tag(scope);
  let tag = v8_str(scope, "WindowProperties");
  window_properties.define_own_property(scope, tag_key.into(), tag.into(), v8::PropertyAttribute::DONT_ENUM | v8::PropertyAttribute::READ_ONLY);
  if let Some(window_prototype) = global.get_prototype(scope).and_then(|value| value.to_object(scope)) {
    window_prototype.set_prototype(scope, window_properties.into());
  }
  bindings::install_window_globals(scope, global);
  crate::impls::misc::install_node_filter(scope, global);
  crate::impls::iterators::install_realm_fixups(scope, global);
  crate::impls::policy::apply_staged(realm);
  let key = v8_str(scope, "SharedArrayBuffer");
  let shared = global.get(scope, key.into());
  global.delete(scope, key.into());
  if cross_origin_isolated(realm) {
    if let Some(shared) = shared {
      global.define_own_property(scope, key.into(), shared, v8::PropertyAttribute::DONT_ENUM);
    }
  }
  crate::impls::scripts::install_engine_overrides(scope, global);
  install_debug_hooks(scope, global);
  realm
}

pub fn install_debug_hooks<'s>(scope: &mut v8::PinScope<'s, '_>, global: v8::Local<'s, v8::Object>) {
  let inject = std::env::var("CF_INJECT").ok();
  if std::env::var("CF_DEBUG").is_err() && inject.is_none() {
    return;
  }
  let function = v8::Function::new(scope, debug_log).unwrap();
  let key = v8_str(scope, "__hostLog");
  global.define_own_property(scope, key.into(), function.into(), v8::PropertyAttribute::DONT_ENUM);
  if std::env::var("CF_DEBUG").is_ok() {
    let source = v8_str(scope, "for (const name of ['log', 'warn', 'error', 'info', 'debug']) console[name] = (...items) => __hostLog('console.' + name, ...items.map(String));");
    if let Some(script) = v8::Script::compile(scope, source, None) {
      script.run(scope);
    }
  }
  let Some(source) = inject.and_then(|path| std::fs::read_to_string(path).ok()) else { return };
  let source = v8_str(scope, &source);
  v8::tc_scope!(let tc, scope);
  if let Some(script) = v8::Script::compile(tc, source, None) {
    script.run(tc);
  }
  if let Some(exception) = tc.exception() {
    eprintln!("js: inject failed: {}", exception.to_rust_string_lossy(tc));
  }
}

fn debug_log<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, _rv: v8::ReturnValue<'s, v8::Value>) {
  let parts: Vec<String> = (0..args.length()).map(|index| args.get(index).to_rust_string_lossy(scope)).collect();
  eprintln!("js: {}", parts.join(" "));
}

thread_local! {
  static TOKENS: std::cell::RefCell<HashMap<String, v8::Global<v8::Value>>> = std::cell::RefCell::new(HashMap::new());
}

pub fn security_token<'s>(scope: &mut v8::PinScope<'s, '_>, origin: &str) -> v8::Local<'s, v8::Value> {
  if let Some(existing) = TOKENS.with(|tokens| tokens.borrow().get(origin).map(|global| v8::Local::new(scope, global))) {
    return existing;
  }
  let token: v8::Local<v8::Value> = v8::Object::new(scope).into();
  let global = v8::Global::new(scope, token);
  TOKENS.with(|tokens| tokens.borrow_mut().insert(origin.to_string(), global));
  token
}

pub fn this_realm<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> RealmId {
  let this = args.this();
  if let Some(id) = crate::impls::events::target_obj(scope, this) {
    if let Some(realm) = with(|host| match host.objects[id as usize].backing {
      Backing::Window(realm) => Some(realm),
      _ => None,
    }) {
      return realm;
    }
  }
  host::realm_of_context(scope)
}

pub fn realm_for_receiver<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> RealmId {
  match crate::impls::events::target_obj(scope, args.this()) {
    Some(id) => with(|host| match host.objects[id as usize].backing {
      Backing::Window(realm) => realm,
      _ => host.objects[id as usize].realm,
    }),
    None => host::realm_of_context(scope),
  }
}

pub fn window_value<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) -> v8::Local<'s, v8::Value> {
  let context = host::context_of(scope, realm);
  context.global(scope).into()
}

pub fn window_view<'s>(scope: &mut v8::PinScope<'s, '_>, viewer: RealmId, target: RealmId) -> v8::Local<'s, v8::Value> {
  let (viewer_origin, target_origin) = with(|host| (host.realms[viewer as usize].origin.clone(), host.realms[target as usize].origin.clone()));
  if viewer_origin == target_origin {
    return window_value(scope, target);
  }
  crate::impls::frames::cross_origin_view(scope, viewer, target)
}

h!(get_window(scope, args, rv) {
  let realm = this_realm(scope, args);
  rv.set(window_value(scope, realm));
  Ok(())
});

h!(get_document(scope, args, rv) {
  let realm = this_realm(scope, args);
  let doc = with(|host| host.realms[realm as usize].doc);
  set_node(scope, rv, Some(doc))
});

h!(get_name(scope, args, rv) {
  let realm = this_realm(scope, args);
  let name = with(|host| host.realms[realm as usize].name.clone());
  set_str(scope, rv, &name)
});

h!(set_name(scope, args, rv) {
  let realm = this_realm(scope, args);
  let name = arg_string(scope, args, 0)?;
  with(|host| host.realms[realm as usize].name = name);
  Ok(())
});

h!(get_closed(scope, args, rv) {
  let realm = this_realm(scope, args);
  rv.set_bool(with(|host| host.realms[realm as usize].closed));
  Ok(())
});

pub fn child_realms(realm: RealmId) -> Vec<RealmId> {
  with(|host| {
    let doc = host.realms[realm as usize].doc;
    let frames: Vec<NodeId> = host.dom.descendants(doc).into_iter().filter(|id| host.dom.node(*id).is_html("iframe")).collect();
    frames.into_iter().filter_map(|frame| host.dom.node(frame).element().and_then(|element| element.frame)).filter(|child| !host.realms[*child as usize].closed).collect()
  })
}

h!(get_length(scope, args, rv) {
  let realm = this_realm(scope, args);
  rv.set_uint32(child_realms(realm).len() as u32);
  Ok(())
});

h!(get_top(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let mut top = realm;
  while let Some(parent) = with(|host| host.realms[top as usize].parent) {
    top = parent;
  }
  let viewer = host::realm_of_context(scope);
  rv.set(window_view(scope, viewer, top));
  Ok(())
});

h!(get_parent(scope, args, rv) {
  let realm = this_realm(scope, args);
  let parent = with(|host| host.realms[realm as usize].parent).unwrap_or(realm);
  let viewer = host::realm_of_context(scope);
  rv.set(window_view(scope, viewer, parent));
  Ok(())
});

h!(get_frame_element(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let (frame, parent) = with(|host| (host.realms[realm as usize].frame_element, host.realms[realm as usize].parent));
  let same_origin = parent.map(|parent| with(|host| host.realms[parent as usize].origin == host.realms[realm as usize].origin)).unwrap_or(false);
  set_node(scope, rv, frame.filter(|_| same_origin))
});

h!(get_opener(scope, args, rv) {
  rv.set_null();
  Ok(())
});

h!(get_origin(scope, args, rv) {
  let realm = this_realm(scope, args);
  let origin = with(|host| host.realms[realm as usize].origin.clone());
  set_str(scope, rv, &origin)
});

h!(get_is_secure_context(scope, args, rv) {
  let realm = this_realm(scope, args);
  let secure = with(|host| host.realms[realm as usize].origin.starts_with("https://") || host.realms[realm as usize].origin.starts_with("http://localhost"));
  rv.set_bool(secure);
  Ok(())
});

h!(get_false(scope, args, rv) {
  rv.set_bool(false);
  Ok(())
});

h!(get_event(scope, args, rv) {
  let realm = this_realm(scope, args);
  match crate::impls::events::current_event(realm) {
    Some(event) => rv.set(crate::impls::events::obj_value(scope, event)),
    None => rv.set_undefined(),
  }
  Ok(())
});

h!(get_true(scope, args, rv) {
  rv.set_bool(true);
  Ok(())
});

pub fn cross_origin_isolated(realm: RealmId) -> bool {
  let mut current = realm;
  loop {
    let (kind, parent) = with(|host| (host.realms[current as usize].kind, host.realms[current as usize].parent));
    if let Some(isolated) = crate::impls::policy::isolated(current) {
      return isolated;
    }
    match kind {
      RealmKind::Frame | RealmKind::Page => return false,
      _ => match parent {
        Some(parent) => current = parent,
        None => return with(|host| host.misc.get("worker-isolated").and_then(|value| value.downcast_ref::<bool>()).copied().unwrap_or(false)),
      },
    }
  }
}

h!(get_cross_origin_isolated(scope, args, rv) {
  let realm = this_realm(scope, args);
  rv.set_bool(cross_origin_isolated(realm));
  Ok(())
});

pub fn singleton<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, key: &'static str, iface: &str, make: impl FnOnce() -> Backing) -> v8::Local<'s, v8::Object> {
  if let Some(id) = with(|host| host.realms[realm as usize].singletons.get(key).copied()) {
    if let Some(wrapper) = host::wrapper(scope, id) {
      return wrapper;
    }
  }
  let id = host::add_object(make(), realm);
  with(|host| host.realms[realm as usize].singletons.insert(key, id));
  host::create_wrapper(scope, id, iface)
}

pub fn singleton_realm(id: ObjId) -> RealmId {
  with(|host| host.objects[id as usize].realm)
}

macro_rules! singleton_getter {
  ($name:ident, $key:expr, $iface:expr) => {
    h!($name(scope, args, rv) {
      let realm = this_realm(scope, args);
      let object = singleton(scope, realm, $key, $iface, || Backing::Plain);
      rv.set(object.into());
      Ok(())
    });
  };
}

singleton_getter!(get_location, "location", "Location");
singleton_getter!(get_history, "history", "History");
singleton_getter!(get_navigator, "navigator", "Navigator");
singleton_getter!(get_screen, "screen", "Screen");
singleton_getter!(get_custom_elements, "customElements", "CustomElementRegistry");
singleton_getter!(get_navigation, "navigation", "Navigation");
singleton_getter!(get_locationbar, "locationbar", "BarProp");
singleton_getter!(get_menubar, "menubar", "BarProp");
singleton_getter!(get_personalbar, "personalbar", "BarProp");
singleton_getter!(get_scrollbars, "scrollbars", "BarProp");
singleton_getter!(get_statusbar, "statusbar", "BarProp");
singleton_getter!(get_toolbar, "toolbar", "BarProp");
singleton_getter!(get_external, "external", "External");
singleton_getter!(get_visual_viewport, "visualViewport", "VisualViewport");
singleton_getter!(get_style_media, "styleMedia", "StyleMedia");
singleton_getter!(get_performance, "performance", "Performance");
singleton_getter!(get_crypto, "crypto", "Crypto");
singleton_getter!(get_indexed_db, "indexedDB", "IDBFactory");
h!(get_caches(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    return Err(Throw::Dom("SecurityError", "Failed to read the 'caches' property from 'Window': Cache storage isn't available on detached context. No browser interface broker.".into()));
  }
  let object = singleton(scope, realm, "caches", "CacheStorage", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});
singleton_getter!(get_cookie_store, "cookieStore", "CookieStore");
singleton_getter!(get_speech_synthesis, "speechSynthesis", "SpeechSynthesis");
singleton_getter!(get_trusted_types, "trustedTypes", "TrustedTypePolicyFactory");
singleton_getter!(get_scheduler, "scheduler", "Scheduler");
singleton_getter!(get_document_picture_in_picture, "documentPictureInPicture", "DocumentPictureInPicture");
singleton_getter!(get_launch_queue, "launchQueue", "LaunchQueue");
singleton_getter!(get_shared_storage, "sharedStorage", "SharedStorage");

h!(get_local_storage(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let object = singleton(scope, realm, "localStorage", "Storage", || Backing::Data(Box::new(crate::impls::misc::StorageData { kind: "local", realm })));
  rv.set(object.into());
  Ok(())
});

h!(get_session_storage(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let object = singleton(scope, realm, "sessionStorage", "Storage", || Backing::Data(Box::new(crate::impls::misc::StorageData { kind: "session", realm })));
  rv.set(object.into());
  Ok(())
});

pub struct Metrics {
  pub inner_width: f64,
  pub inner_height: f64,
  pub outer_width: f64,
  pub outer_height: f64,
  pub screen_x: f64,
  pub screen_y: f64,
  pub device_pixel_ratio: f64,
}

pub fn is_detached(realm: RealmId) -> bool {
  with(|host| {
    let realm = &host.realms[realm as usize];
    realm.closed && matches!(realm.kind, RealmKind::Frame | RealmKind::Blank)
  })
}

pub fn metrics(realm: RealmId) -> Metrics {
  if is_detached(realm) {
    return Metrics { inner_width: 0.0, inner_height: 0.0, outer_width: 0.0, outer_height: 0.0, screen_x: 0.0, screen_y: 0.0, device_pixel_ratio: 0.0 };
  }
  let (kind, frame) = with(|host| (host.realms[realm as usize].kind, host.realms[realm as usize].frame_element));
  let (inner_width, inner_height) = match (kind, frame) {
    (RealmKind::Frame, _) => crate::impls::layout::WIDGET_FRAME,
    (_, Some(frame)) => crate::impls::layout::frame_viewport(frame),
    _ => (machine_window("innerWidth", 1366.0), machine_window("innerHeight", 757.0)),
  };
  let position = crate::machine::window_position;
  Metrics { inner_width, inner_height, outer_width: machine_window("outerWidth", 1366.0), outer_height: machine_window("outerHeight", 900.0), screen_x: position("screenX"), screen_y: position("screenY"), device_pixel_ratio: machine_window("devicePixelRatio", 1.0) }
}

fn machine_window(key: &str, recorded: f64) -> f64 {
  crate::machine::window(key, recorded)
}

macro_rules! metric_getter {
  ($name:ident, |$metrics:ident| $value:expr) => {
    h!($name(scope, args, rv) {
      let realm = this_realm(scope, args);
      let $metrics = metrics(realm);
      rv.set_double($value);
      Ok(())
    });
  };
}

metric_getter!(get_inner_width, |m| m.inner_width);
metric_getter!(get_inner_height, |m| m.inner_height);
metric_getter!(get_outer_width, |m| m.outer_width);
metric_getter!(get_outer_height, |m| m.outer_height);
metric_getter!(get_screen_x, |m| m.screen_x);
metric_getter!(get_screen_y, |m| m.screen_y);
metric_getter!(get_device_pixel_ratio, |m| m.device_pixel_ratio);
metric_getter!(get_zero, |m| 0.0);

h!(visual_viewport_value(scope, args, rv) {
  let realm = realm_for_receiver(scope, args);
  let metrics = metrics(realm);
  let value = match member_name(args).as_str() {
    "width" => metrics.inner_width,
    "height" => metrics.inner_height,
    "scale" => 1.0,
    _ => 0.0,
  };
  rv.set_double(value);
  Ok(())
});

fn start_timer<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, repeat: bool) -> Result<u32, Throw> {
  let realm = this_realm(scope, args);
  let handler = args.get(0);
  let callback: v8::Local<v8::Value> = if handler.is_function() {
    handler
  } else {
    let source = host::to_string(scope, handler)?;
    v8_str(scope, &source).into()
  };
  let delay = if args.length() > 1 { args.get(1).number_value(scope).unwrap_or(0.0) } else { 0.0 };
  let delay = if delay.is_finite() { delay.max(0.0).min(2147483647.0) } else { 0.0 };
  let mut extra = Vec::new();
  for index in 2..args.length() {
    extra.push(v8::Global::new(scope, args.get(index)));
  }
  let timer = Timer { realm, callback: v8::Global::new(scope, callback), args: extra, interval: if repeat { Some(std::time::Duration::from_secs_f64(delay.max(1.0) / 1000.0)) } else { None }, nesting: 0 };
  if delay >= 10.0 {
    host::log(format!("timer {} ms realm {realm}", delay));
  }
  Ok(host::add_timer(timer, delay))
}

h!(set_timeout(scope, args, rv) {
  need(args, 1, "setTimeout", "Window")?;
  rv.set_uint32(start_timer(scope, args, false)?);
  Ok(())
});

h!(set_interval(scope, args, rv) {
  need(args, 1, "setInterval", "Window")?;
  rv.set_uint32(start_timer(scope, args, true)?);
  Ok(())
});

h!(clear_timer(scope, args, rv) {
  let id = args.get(0).uint32_value(scope).unwrap_or(0);
  host::clear_timer(id);
  Ok(())
});

h!(request_animation_frame(scope, args, rv) {
  need(args, 1, "requestAnimationFrame", "Window")?;
  let realm = this_realm(scope, args);
  let callback = args.get(0);
  if !callback.is_function() {
    return Err(Throw::Type("Failed to execute 'requestAnimationFrame' on 'Window': The callback provided as parameter 1 is not a function.".into()));
  }
  let now = crate::impls::performance::now(realm);
  let frame = 1000.0 / 60.0;
  let next = ((now / frame).floor() + 1.0) * frame;
  let timer = Timer { realm, callback: v8::Global::new(scope, callback), args: vec![v8::Global::new(scope, v8::Local::<v8::Value>::from(v8::Number::new(scope, -1.0)))], interval: None, nesting: 0 };
  rv.set_uint32(host::add_timer(timer, next - now));
  Ok(())
});

h!(request_idle_callback(scope, args, rv) {
  need(args, 1, "requestIdleCallback", "Window")?;
  let realm = this_realm(scope, args);
  let callback = args.get(0);
  let timer = Timer { realm, callback: v8::Global::new(scope, callback), args: vec![v8::Global::new(scope, v8::Local::<v8::Value>::from(v8::Number::new(scope, -2.0)))], interval: None, nesting: 0 };
  rv.set_uint32(host::add_timer(timer, 1.0));
  Ok(())
});

h!(queue_microtask(scope, args, rv) {
  need(args, 1, "queueMicrotask", "Window")?;
  let callback = v8::Local::<v8::Function>::try_from(args.get(0)).map_err(|_| Throw::Type("Failed to execute 'queueMicrotask' on 'Window': The callback provided as parameter 1 is not a function.".into()))?;
  scope.enqueue_microtask(callback);
  Ok(())
});

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(bytes: &[u8]) -> String {
  let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
  for chunk in bytes.chunks(3) {
    let value = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
    out.push(BASE64[(value >> 18) as usize & 63] as char);
    out.push(BASE64[(value >> 12) as usize & 63] as char);
    out.push(if chunk.len() > 1 { BASE64[(value >> 6) as usize & 63] as char } else { '=' });
    out.push(if chunk.len() > 2 { BASE64[value as usize & 63] as char } else { '=' });
  }
  out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
  let cleaned: Vec<u8> = text.bytes().filter(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')).collect();
  let mut cleaned = cleaned;
  if cleaned.len() % 4 == 0 {
    while cleaned.last() == Some(&b'=') {
      cleaned.pop();
    }
    if text.trim_end_matches(|c: char| c.is_ascii_whitespace()).ends_with("===") {
      return None;
    }
  }
  if cleaned.len() % 4 == 1 {
    return None;
  }
  const DECODE: [u8; 256] = {
    let mut table = [255u8; 256];
    let mut index = 0;
    while index < 64 {
      table[BASE64[index] as usize] = index as u8;
      index += 1;
    }
    table
  };
  let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
  let mut buffer = 0u32;
  let mut bits = 0;
  for byte in cleaned {
    let value = DECODE[byte as usize];
    if value == 255 {
      return None;
    }
    let value = value as u32;
    buffer = buffer << 6 | value;
    bits += 6;
    if bits >= 8 {
      bits -= 8;
      out.push((buffer >> bits) as u8);
      buffer &= (1 << bits) - 1;
    }
  }
  Some(out)
}

h!(btoa(scope, args, rv) {
  need(args, 1, "btoa", "Window")?;
  let text = arg_string(scope, args, 0)?;
  let mut bytes = Vec::with_capacity(text.len());
  for character in text.chars() {
    let code = character as u32;
    if code > 255 {
      return Err(Throw::Dom("InvalidCharacterError", "Failed to execute 'btoa' on 'Window': The string to be encoded contains characters outside of the Latin1 range.".into()));
    }
    bytes.push(code as u8);
  }
  set_str(scope, rv, &base64_encode(&bytes))
});

h!(atob(scope, args, rv) {
  need(args, 1, "atob", "Window")?;
  let input = args.get(0).to_string(scope).ok_or(Throw::Pending)?;
  let invalid = || Throw::Dom("InvalidCharacterError", "Failed to execute 'atob' on 'Window': The string to be decoded is not correctly encoded.".into());
  if !input.contains_only_onebyte() {
    return Err(invalid());
  }
  let mut encoded = vec![0u8; input.length()];
  input.write_one_byte_v2(scope, 0, &mut encoded, v8::WriteFlags::empty());
  let text = std::str::from_utf8(&encoded).map_err(|_| invalid())?;
  let bytes = base64_decode(text).ok_or_else(invalid)?;
  let output = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal).ok_or(Throw::Pending)?;
  rv.set(output.into());
  Ok(())
});

h!(post_message(scope, args, rv) {
  need(args, 1, "postMessage", "Window")?;
  let target = this_realm(scope, args);
  let source = host::realm_of_context(scope);
  let options = args.get(1);
  let target_origin = if options.is_object() && !options.is_array() { dict_string(scope, options, "targetOrigin").unwrap_or_else(|| "/".into()) } else if options.is_undefined() { "/".into() } else { arg_string(scope, args, 1)? };
  crate::impls::frames::post_message(scope, source, target, args.get(0), &target_origin)?;
  Ok(())
});

h!(get_computed_style(scope, args, rv) {
  need(args, 1, "getComputedStyle", "Window")?;
  let node = host::value_node(scope, args.get(0)).filter(|node| host::dom(|dom| dom.node(*node).is_element())).ok_or_else(|| Throw::Type("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.".into()))?;
  let pseudo = if args.length() > 1 && !args.get(1).is_null_or_undefined() { Some(arg_string(scope, args, 1)?) } else { None };
  let style = crate::impls::css::computed_style(scope, node, pseudo);
  rv.set(style.into());
  Ok(())
});

h!(match_media(scope, args, rv) {
  need(args, 1, "matchMedia", "Window")?;
  let query = arg_string(scope, args, 0)?;
  let realm = this_realm(scope, args);
  let list = crate::impls::misc::media_query_list(scope, &query, realm);
  rv.set(list.into());
  Ok(())
});

h!(noop(scope, args, rv) {
  Ok(())
});

h!(structured_clone(scope, args, rv) {
  need(args, 1, "structuredClone", "Window")?;
  let realm = host::realm_of_context(scope);
  let copy = crate::impls::frames::clone_value_for(scope, args.get(0), realm, "structuredClone", "Window")?;
  rv.set(copy);
  Ok(())
});

h!(report_error(scope, args, rv) {
  let realm = this_realm(scope, args);
  host::report_exception(scope, args.get(0), "reportError");
  fire_error_event(scope, realm, args.get(0));
  Ok(())
});

h!(get_selection(scope, args, rv) {
  let realm = this_realm(scope, args);
  if is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let object = singleton(scope, realm, "selection", "Selection", crate::impls::range::selection_backing);
  rv.set(object.into());
  Ok(())
});

h!(get_client_information(scope, args, rv) {
  get_navigator(scope, args, rv)
});

h!(get_frames(scope, args, rv) {
  get_window(scope, args, rv)
});

h!(window_fetch(scope, args, rv) {
  crate::impls::network::fetch(scope, args, rv)
});

pub fn error_handler_args<'s>(scope: &mut v8::PinScope<'s, '_>, event: ObjId) -> Vec<v8::Local<'s, v8::Value>> {
  let names = ["message", "filename", "lineno", "colno", "error"];
  names
    .iter()
    .map(|name| {
      let value = crate::impls::events::event_data(event, |data| data.extra.get(*name).map(v8::Global::clone)).flatten();
      match value {
        Some(global) => v8::Local::new(scope, &global),
        None => v8::undefined(scope).into(),
      }
    })
    .collect()
}

pub fn fire_error_event<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, exception: v8::Local<'s, v8::Value>) {
  if REPORTING.with(|reporting| reporting.replace(true)) {
    return;
  }
  fire_error_event_now(scope, realm, exception);
  REPORTING.with(|reporting| reporting.set(false));
}

thread_local! {
  static REPORTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn fire_error_event_now<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, exception: v8::Local<'s, v8::Value>) {
  let has_listener = with(|host| {
    let window = host.realms.get(realm as usize).map(|realm| realm.window);
    window.map(|window| host.objects[window as usize].listeners.iter().any(|listener| !listener.removed && listener.kind == "error")).unwrap_or(false)
  });
  if !has_listener {
    return;
  }
  let message = exception.to_rust_string_lossy(scope);
  let stamp = crate::impls::performance::now(realm);
  let mut data = EventData::new("error", false, true, true, stamp);
  let message_value: v8::Local<v8::Value> = v8_str(scope, &format!("Uncaught {message}")).into();
  data.extra.insert("message".into(), v8::Global::new(scope, message_value));
  data.extra.insert("error".into(), v8::Global::new(scope, exception));
  let (event, _) = crate::impls::events::create_event(scope, realm, "ErrorEvent", data);
  let window = with(|host| host.realms[realm as usize].window);
  crate::impls::events::dispatch(scope, window, event);
}

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  vec![
    ("Window", "window", Get, get_window),
    ("Window", "self", Get, get_window),
    ("Window", "frames", Get, get_frames),
    ("Window", "globalThis", Get, get_window),
    ("Window", "document", Get, get_document),
    ("Window", "name", Get, get_name),
    ("Window", "name", Set, set_name),
    ("Window", "location", Get, get_location),
    ("Window", "history", Get, get_history),
    ("Window", "navigation", Get, get_navigation),
    ("Window", "customElements", Get, get_custom_elements),
    ("Window", "locationbar", Get, get_locationbar),
    ("Window", "menubar", Get, get_menubar),
    ("Window", "personalbar", Get, get_personalbar),
    ("Window", "scrollbars", Get, get_scrollbars),
    ("Window", "statusbar", Get, get_statusbar),
    ("Window", "toolbar", Get, get_toolbar),
    ("Window", "closed", Get, get_closed),
    ("Window", "length", Get, get_length),
    ("Window", "top", Get, get_top),
    ("Window", "opener", Get, get_opener),
    ("Window", "parent", Get, get_parent),
    ("Window", "frameElement", Get, get_frame_element),
    ("Window", "navigator", Get, get_navigator),
    ("Window", "clientInformation", Get, get_client_information),
    ("Window", "origin", Get, get_origin),
    ("Window", "external", Get, get_external),
    ("Window", "screen", Get, get_screen),
    ("Window", "innerWidth", Get, get_inner_width),
    ("Window", "innerWidth", Set, noop),
    ("Window", "innerHeight", Set, noop),
    ("Window", "outerWidth", Set, noop),
    ("Window", "outerHeight", Set, noop),
    ("Window", "screenX", Set, noop),
    ("Window", "screenY", Set, noop),
    ("Window", "screenLeft", Set, noop),
    ("Window", "screenTop", Set, noop),
    ("Window", "devicePixelRatio", Set, noop),
    ("Window", "innerHeight", Get, get_inner_height),
    ("Window", "outerWidth", Get, get_outer_width),
    ("Window", "outerHeight", Get, get_outer_height),
    ("Window", "scrollX", Get, get_zero),
    ("Window", "scrollY", Get, get_zero),
    ("Window", "pageXOffset", Get, get_zero),
    ("Window", "pageYOffset", Get, get_zero),
    ("Window", "screenX", Get, get_screen_x),
    ("Window", "screenY", Get, get_screen_y),
    ("Window", "screenLeft", Get, get_screen_x),
    ("Window", "screenTop", Get, get_screen_y),
    ("Window", "devicePixelRatio", Get, get_device_pixel_ratio),
    ("Window", "visualViewport", Get, get_visual_viewport),
    ("VisualViewport", "width", Get, visual_viewport_value),
    ("VisualViewport", "height", Get, visual_viewport_value),
    ("VisualViewport", "offsetLeft", Get, visual_viewport_value),
    ("VisualViewport", "offsetTop", Get, visual_viewport_value),
    ("VisualViewport", "pageLeft", Get, visual_viewport_value),
    ("VisualViewport", "pageTop", Get, visual_viewport_value),
    ("VisualViewport", "scale", Get, visual_viewport_value),
    ("Window", "styleMedia", Get, get_style_media),
    ("Window", "event", Get, get_event),
    ("Window", "isSecureContext", Get, get_is_secure_context),
    ("Window", "crossOriginIsolated", Get, get_cross_origin_isolated),
    ("Window", "credentialless", Get, get_false),
    ("Window", "originAgentCluster", Get, get_true),
    ("Window", "performance", Get, get_performance),
    ("Window", "crypto", Get, get_crypto),
    ("Window", "indexedDB", Get, get_indexed_db),
    ("Window", "localStorage", Get, get_local_storage),
    ("Window", "sessionStorage", Get, get_session_storage),
    ("Window", "caches", Get, get_caches),
    ("Window", "cookieStore", Get, get_cookie_store),
    ("Window", "speechSynthesis", Get, get_speech_synthesis),
    ("Window", "trustedTypes", Get, get_trusted_types),
    ("Window", "scheduler", Get, get_scheduler),
    ("Window", "documentPictureInPicture", Get, get_document_picture_in_picture),
    ("Window", "launchQueue", Get, get_launch_queue),
    ("Window", "sharedStorage", Get, get_shared_storage),
    ("Window", "setTimeout", Method, set_timeout),
    ("Window", "setInterval", Method, set_interval),
    ("Window", "clearTimeout", Method, clear_timer),
    ("Window", "clearInterval", Method, clear_timer),
    ("Window", "requestAnimationFrame", Method, request_animation_frame),
    ("Window", "webkitRequestAnimationFrame", Method, request_animation_frame),
    ("Window", "cancelAnimationFrame", Method, clear_timer),
    ("Window", "webkitCancelAnimationFrame", Method, clear_timer),
    ("Window", "requestIdleCallback", Method, request_idle_callback),
    ("Window", "cancelIdleCallback", Method, clear_timer),
    ("Window", "queueMicrotask", Method, queue_microtask),
    ("Window", "btoa", Method, btoa),
    ("Window", "atob", Method, atob),
    ("Window", "postMessage", Method, post_message),
    ("Window", "getComputedStyle", Method, get_computed_style),
    ("Window", "matchMedia", Method, match_media),
    ("Window", "structuredClone", Method, structured_clone),
    ("Window", "reportError", Method, report_error),
    ("Window", "getSelection", Method, get_selection),
    ("Window", "fetch", Method, window_fetch),
    ("Window", "focus", Method, noop),
    ("Window", "blur", Method, noop),
    ("Window", "stop", Method, noop),
    ("Window", "print", Method, noop),
    ("Window", "captureEvents", Method, noop),
    ("Window", "releaseEvents", Method, noop),
    ("Window", "scroll", Method, noop),
    ("Window", "scrollTo", Method, noop),
    ("Window", "scrollBy", Method, noop),
    ("Window", "moveTo", Method, noop),
    ("Window", "moveBy", Method, noop),
    ("Window", "resizeTo", Method, noop),
    ("Window", "resizeBy", Method, noop),
  ]
}
