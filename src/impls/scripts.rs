use crate::dom::{NodeData, NodeId, RealmId};
use crate::host::{self, dom, dom_mut, with};
use crate::net::{self, Request};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

thread_local! {
  static LOAD_DELAY: RefCell<HashMap<RealmId, usize>> = RefCell::new(HashMap::new());
  static LOADED: RefCell<HashMap<RealmId, bool>> = RefCell::new(HashMap::new());
}

/// Parser-blocking script queue (local patch, see VENDORED.md): classic
/// parser-inserted scripts run strictly in document order per realm, like a
/// browser parser — an external script executes only after every earlier
/// parser script of its realm has run, however the fetches complete.
/// Dynamically inserted scripts keep the usual async behavior (no slot).
enum QueuedExec {
  Inline { node: NodeId, source: String, url: String, line: i32 },
  External { node: NodeId, source: Option<String>, url: String },
  Module { node: NodeId, url: String },
  ModuleInline { node: NodeId, source: String, url: String },
}

struct ScriptQueue {
  next: usize,
  counter: usize,
  slots: HashMap<usize, QueuedExec>,
}

thread_local! {
  static SCRIPT_QUEUES: RefCell<HashMap<RealmId, ScriptQueue>> = RefCell::new(HashMap::new());
}

fn script_slot(realm: RealmId) -> usize {
  SCRIPT_QUEUES.with(|queues| {
    let mut queues = queues.borrow_mut();
    let queue = queues.entry(realm).or_insert(ScriptQueue { next: 0, counter: 0, slots: HashMap::new() });
    let slot = queue.counter;
    queue.counter += 1;
    slot
  })
}

thread_local! {
  /// Realms currently inside load_document's parse phase (local patch):
  /// module slots defer until parsing completes, like browser deferred
  /// scripts, so module code sees the full DOM.
  static PARSING: RefCell<std::collections::HashSet<RealmId>> = RefCell::new(std::collections::HashSet::new());
}

fn store_ready<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, slot: usize, exec: QueuedExec) {
  SCRIPT_QUEUES.with(|queues| {
    if let Some(queue) = queues.borrow_mut().get_mut(&realm) {
      queue.slots.insert(slot, exec);
    }
  });
  drain_script_queue(scope, realm);
}

fn drain_script_queue<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) {
  loop {
    let deferred = PARSING.with(|parsing| parsing.borrow().contains(&realm)) && SCRIPT_QUEUES.with(|queues| {
      let queues = queues.borrow();
      matches!(queues.get(&realm).and_then(|queue| queue.slots.get(&queue.next)), Some(QueuedExec::Module { .. } | QueuedExec::ModuleInline { .. }))
    });
    if deferred {
      break;
    }
    let item = SCRIPT_QUEUES.with(|queues| {
      let mut queues = queues.borrow_mut();
      match queues.get_mut(&realm) {
        Some(queue) => {
          let item = queue.slots.remove(&queue.next);
          if item.is_some() {
            queue.next += 1;
          }
          item
        }
        None => None,
      }
    });
    match item {
      Some(QueuedExec::Inline { node, source, url, line }) => execute(scope, node, &source, &url, line),
      Some(QueuedExec::External { node, source: Some(source), url }) => {
        execute(scope, node, &source, &url, 0);
        fire_element_event(scope, node, "load");
      }
      Some(QueuedExec::External { node, source: None, .. }) => fire_element_event(scope, node, "error"),
      Some(QueuedExec::Module { node, url }) => {
        let done = realm_of_node(node).map(|realm| load_and_evaluate_module(scope, realm, &url, None).is_some()).unwrap_or(false);
        fire_element_event(scope, node, if done { "load" } else { "error" });
      }
      Some(QueuedExec::ModuleInline { node, source, url }) => {
        let done = realm_of_node(node).map(|realm| load_and_evaluate_module(scope, realm, &url, Some(source)).is_some()).unwrap_or(false);
        fire_element_event(scope, node, if done { "load" } else { "error" });
      }
      None => break,
    }
  }
  SCRIPT_QUEUES.with(|queues| {
    let mut queues = queues.borrow_mut();
    if matches!(queues.get(&realm), Some(queue) if queue.slots.is_empty() && queue.next == queue.counter) {
      queues.remove(&realm);
    }
  });
}

/// ES module support (local patch, see VENDORED.md): modules are compiled
/// with `compile_module` and instantiated through a resolve callback that
/// fetches each dependency with a blocking curl subprocess (the callback is
/// synchronous; module graphs on player pages are small and public).
/// Compiled modules are cached per (realm, url); `import.meta.url` comes
/// from the ScriptOrigin resource name.
thread_local! {
  static MODULE_CACHE: RefCell<HashMap<(RealmId, String), v8::Global<v8::Module>>> = RefCell::new(HashMap::new());
  static MODULE_URLS: RefCell<HashMap<i32, String>> = RefCell::new(HashMap::new());
  static CURRENT_MODULE_REALM: Cell<Option<RealmId>> = const { Cell::new(None) };
  static MODULE_PROXY: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn set_module_proxy(proxy: Option<String>) {
  MODULE_PROXY.with(|slot| *slot.borrow_mut() = proxy);
}

fn fetch_module_source(url: &str) -> Option<String> {
  let fetch_url = url.split('#').next().unwrap_or(url);
  let curl_bin = std::env::var("CF_CURL_BIN").unwrap_or_else(|_| "curl".to_string());
  let mut command = std::process::Command::new(&curl_bin);
  command.arg("-sS").arg("-L").arg("--max-time").arg("20");
  if let Some(proxy) = MODULE_PROXY.with(|slot| slot.borrow().clone()) {
    command.arg("-x").arg(proxy);
  }
  let output = command.arg(fetch_url).output().ok()?;
  if !output.status.success() {
    return None;
  }
  Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn compile_module_cached<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, url: &str, source: &str) -> Option<v8::Local<'s, v8::Module>> {
  if let Some(global) = MODULE_CACHE.with(|cache| cache.borrow().get(&(realm, url.to_string())).cloned()) {
    return Some(v8::Local::new(scope, &global));
  }
  let code = crate::bindings::v8_str(scope, source);
  let name = crate::bindings::v8_str(scope, url);
  let origin = v8::ScriptOrigin::new(scope, name.into(), 0, 0, false, -1, None, false, false, true, None);
  let mut source_obj = v8::script_compiler::Source::new(code, Some(&origin));
  let module = v8::script_compiler::compile_module(scope, &mut source_obj)?;
  MODULE_CACHE.with(|cache| cache.borrow_mut().insert((realm, url.to_string()), v8::Global::new(scope, module)));
  MODULE_URLS.with(|urls| urls.borrow_mut().insert(module.get_identity_hash().get(), url.to_string()));
  Some(module)
}

fn resolve_module_callback<'s>(context: v8::Local<'s, v8::Context>, specifier: v8::Local<'s, v8::String>, _attributes: v8::Local<'s, v8::FixedArray>, referrer: v8::Local<'s, v8::Module>) -> Option<v8::Local<'s, v8::Module>> {
  v8::callback_scope!(unsafe scope, context);
  let realm = CURRENT_MODULE_REALM.with(|current| current.get())?;
  let spec = specifier.to_rust_string_lossy(scope);
  let referrer_url = MODULE_URLS.with(|urls| urls.borrow().get(&referrer.get_identity_hash().get()).cloned()).unwrap_or_else(|| with(|host| host.realms[realm as usize].url.clone()));
  let resolved = crate::impls::location::resolve_url(&referrer_url, &spec);
  host::log(format!("module resolve {spec} -> {resolved}"));
  if let Some(global) = MODULE_CACHE.with(|cache| cache.borrow().get(&(realm, resolved.clone())).cloned()) {
    return Some(v8::Local::new(scope, &global));
  }
  let source = fetch_module_source(&resolved)?;
  compile_module_cached(scope, realm, &resolved, &source)
}

pub fn load_and_evaluate_module<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, entry_url: &str, entry_source: Option<String>) -> Option<v8::Local<'s, v8::Module>> {
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  v8::tc_scope!(let tc, scope);
  let source = match entry_source {
    Some(source) => source,
    None => fetch_module_source(entry_url)?,
  };
  let module = compile_module_cached(tc, realm, entry_url, &source)?;
  CURRENT_MODULE_REALM.with(|current| current.set(Some(realm)));
  let instantiated = module.instantiate_module(tc, resolve_module_callback);
  CURRENT_MODULE_REALM.with(|current| current.set(None));
  if instantiated != Some(true) {
    if tc.has_caught() {
      if let Some(exception) = tc.exception() {
        let label = with(|host| host.realms[realm as usize].label);
        host::report_exception(tc, exception, label);
      }
    }
    return None;
  }
  if module.evaluate(tc).is_none() {
    if tc.has_caught() {
      if let Some(exception) = tc.exception() {
        let label = with(|host| host.realms[realm as usize].label);
        host::report_exception(tc, exception, label);
      }
    }
    return None;
  }
  host::log(format!("module evaluated realm {realm} {entry_url}"));
  Some(v8::Local::new(tc, module))
}

thread_local! {
  static DYNAMIC_IMPORT_ON: Cell<bool> = const { Cell::new(false) };
  static MODULE_ENABLED: Cell<bool> = const { Cell::new(false) };
}

pub fn set_module_enabled(on: bool) {
  MODULE_ENABLED.with(|flag| flag.set(on));
}

pub fn module_enabled() -> bool {
  MODULE_ENABLED.with(|flag| flag.get())
}

pub fn set_dynamic_import_enabled(on: bool) {
  DYNAMIC_IMPORT_ON.with(|flag| flag.set(on));
}

pub fn dynamic_import_callback<'s>(scope: &mut v8::PinScope<'s, '_>, _options: v8::Local<'s, v8::Data>, resource_name: v8::Local<'s, v8::Value>, specifier: v8::Local<'s, v8::String>, _attributes: v8::Local<'s, v8::FixedArray>) -> Option<v8::Local<'s, v8::Promise>> {
  // Embedded player pages only (see VENDORED.md): intercepting dynamic
  // imports inside Cloudflare challenge frames would fetch them without the
  // clearance cookies/Chromium TLS stack the challenge expects.
  if !DYNAMIC_IMPORT_ON.with(|flag| flag.get()) {
    return None;
  }
  let realm = host::realm_of_context(scope);
  let allowed = match with(|host| host.realms[realm as usize].kind) {
    host::RealmKind::Page => true,
    host::RealmKind::Worker => {
      // Module workers only: classic (challenge PoW) workers keep the
      // no-callback behavior they had upstream.
      let owner = with(|host| host.misc.get("worker-owners").and_then(|value| value.downcast_ref::<Vec<(RealmId, crate::dom::ObjId)>>()).and_then(|owners| owners.iter().find(|(worker_realm, _)| *worker_realm == realm).map(|(_, owner)| *owner)));
      owner.and_then(|owner| host::data_ref::<crate::impls::worker::WorkerData, _>(owner, |data| data.module)).unwrap_or(false)
    }
    _ => false,
  };
  if !allowed {
    return None;
  }
  let referrer = resource_name.to_rust_string_lossy(scope);
  let spec = specifier.to_rust_string_lossy(scope);
  let base = if referrer.is_empty() { with(|host| host.realms[realm as usize].url.clone()) } else { referrer.clone() };
  let resolved = crate::impls::location::resolve_url(&base, &spec);
  host::log(format!("dynamic import {spec} -> {resolved} (referrer {referrer})"));
  let resolver = v8::PromiseResolver::new(scope)?;
  let promise = resolver.get_promise(scope);
  match load_and_evaluate_module(scope, realm, &resolved, None) {
    Some(module) => {
      let namespace = module.get_module_namespace();
      resolver.resolve(scope, namespace.into());
    }
    None => {
      let message = crate::bindings::v8_str(scope, &format!("Failed to load module {resolved}"));
      let error = v8::Exception::error(scope, message);
      resolver.reject(scope, error.into());
    }
  }
  Some(promise)
}

pub fn install_engine_overrides<'s>(_scope: &mut v8::PinScope<'s, '_>, _realm: RealmId) {}

pub fn realm_of_node(node: NodeId) -> Option<RealmId> {
  dom(|dom| {
    let doc = dom.node(node).doc;
    match &dom.node(doc).data {
      NodeData::Document(data) => data.realm,
      _ => None,
    }
  })
}

pub fn delay_load(realm: RealmId) {
  LOAD_DELAY.with(|delay| *delay.borrow_mut().entry(realm).or_insert(0) += 1);
}

pub fn release_load<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) {
  let remaining = LOAD_DELAY.with(|delay| {
    let mut delay = delay.borrow_mut();
    let count = delay.entry(realm).or_insert(1);
    *count = count.saturating_sub(1);
    *count
  });
  if remaining == 0 {
    maybe_finish_load(scope, realm);
  }
}

fn script_url(node: NodeId) -> Option<String> {
  let (src, base) = dom(|dom| (dom.attr(node, "src").map(str::to_string), dom.doc_data(dom.node(node).doc).url.clone()));
  let src = src?;
  if src.is_empty() {
    return None;
  }
  Some(crate::impls::location::resolve_url(&base, &src))
}

fn is_classic(node: NodeId) -> bool {
  dom(|dom| {
    let kind = dom.attr(node, "type").map(|value| value.trim().to_ascii_lowercase());
    matches!(kind.as_deref(), None | Some("") | Some("text/javascript") | Some("application/javascript") | Some("module"))
  })
}

fn is_module(node: NodeId) -> bool {
  dom(|dom| dom.attr(node, "type").map(|value| value.trim().eq_ignore_ascii_case("module")).unwrap_or(false))
}

pub fn execute<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, source: &str, url: &str, line: i32) {
  let rewritten = crate::rewrite::script(url, source);
  let source = rewritten.as_deref().unwrap_or(source);
  let Some(realm) = realm_of_node(node) else { return };
  if with(|host| host.realms[realm as usize].closed) {
    return;
  }
  let doc = dom(|dom| dom.node(node).doc);
  let previous = dom_mut(|dom| std::mem::replace(&mut dom.doc_data_mut(doc).current_script, Some(node)));
  host::log(format!("script run realm {realm} {} bytes {}", source.len(), &url[..url.len().min(100)]));
  if let Ok(directory) = std::env::var("CF_DUMP_SCRIPTS") {
    let name = format!("{directory}/realm{realm}-{}-{}.js", source.len(), url.chars().map(|character| if character.is_ascii_alphanumeric() { character } else { '_' }).collect::<String>().chars().rev().take(40).collect::<String>());
    let _ = std::fs::create_dir_all(&directory);
    let _ = std::fs::write(name, source);
  }
  host::run_script(scope, realm, source, url, line, 0);
  dom_mut(|dom| dom.doc_data_mut(doc).current_script = previous);
  crate::impls::node::run_insertion_steps(scope);
}

pub fn script_connected<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId) {
  let (started, parser_inserted) = dom(|dom| dom.node(node).element().map(|element| (element.already_started, element.parser_inserted)).unwrap_or((true, false)));
  if started || parser_inserted || !is_classic(node) {
    return;
  }
  let src = script_url(node);
  let has_src = dom(|dom| dom.attr(node, "src").is_some());
  if !has_src && dom(|dom| dom.child_text(node)).is_empty() {
    return;
  }
  dom_mut(|dom| dom.node_mut(node).element_mut().unwrap().already_started = true);
  match src {
    Some(url) => fetch_script(scope, node, url, None),
    None => {
      if has_src {
        return;
      }
      let (source, doc_url) = dom(|dom| (dom.child_text(node), dom.doc_data(dom.node(node).doc).url.clone()));
      if is_module(node) {
        if let Some(realm) = realm_of_node(node) {
          let done = load_and_evaluate_module(scope, realm, &format!("{doc_url}#inline-{node}"), Some(source)).is_some();
          fire_element_event(scope, node, if done { "load" } else { "error" });
        }
      } else {
        execute(scope, node, &source, &doc_url, 0);
      }
    }
  }
}

fn fetch_script<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, url: String, slot: Option<usize>) {
  let Some(realm) = realm_of_node(node) else { return };
  delay_load(realm);
  if is_module(node) {
    match slot {
      Some(slot) => store_ready(scope, realm, slot, QueuedExec::Module { node, url }),
      None => {
        let done = load_and_evaluate_module(scope, realm, &url, None).is_some();
        fire_element_event(scope, node, if done { "load" } else { "error" });
      }
    }
    release_load(scope, realm);
    return;
  }
  let (label, referrer) = with(|host| (host.realms[realm as usize].label, host.realms[realm as usize].url.clone()));
  let request = Request { method: "GET".into(), url: url.clone(), headers: Vec::new(), body: None, context: label, kind: "script", referrer: Some(referrer) };
  // Follow same-site redirects like a browser: the Turnstile api.js answers
  // 302 to a versioned path, and a bare send would never execute it.
  net::send_following(
    request,
    Box::new(move |scope, response| {
      match response {
        Ok(response) if (200..300).contains(&response.status) => {
          let source = String::from_utf8_lossy(&response.body).into_owned();
          match slot {
            Some(slot) => store_ready(scope, realm, slot, QueuedExec::External { node, source: Some(source), url }),
            None => {
              execute(scope, node, &source, &url, 0);
              fire_element_event(scope, node, "load");
            }
          }
        }
        _ => match slot {
          Some(slot) => store_ready(scope, realm, slot, QueuedExec::External { node, source: None, url }),
          None => fire_element_event(scope, node, "error"),
        },
      }
      release_load(scope, realm);
    }),
  );
}

pub fn fire_element_event<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, kind: &str) {
  let Some(realm) = realm_of_node(node) else { return };
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  let target = host::node_obj(node);
  crate::impls::events::fire(scope, target, kind, false, false);
}

pub fn parser_script<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, line: u64) {
  if !is_classic(node) {
    return;
  }
  dom_mut(|dom| {
    if let Some(element) = dom.node_mut(node).element_mut() {
      element.already_started = true;
    }
  });
  match script_url(node) {
    Some(url) => {
      let slot = realm_of_node(node).map(script_slot);
      fetch_script(scope, node, url, slot)
    }
    None => {
      let (source, doc_url) = dom(|dom| (dom.child_text(node), dom.doc_data(dom.node(node).doc).url.clone()));
      let line = line as i32 - source.matches('\n').count() as i32 - 1;
      match realm_of_node(node) {
        Some(realm) => {
          let slot = script_slot(realm);
          if is_module(node) {
            store_ready(scope, realm, slot, QueuedExec::ModuleInline { node, source, url: format!("{doc_url}#inline-{node}") });
          } else {
            store_ready(scope, realm, slot, QueuedExec::Inline { node, source, url: doc_url, line: line.max(0) });
          }
        }
        None => execute(scope, node, &source, &doc_url, line.max(0)),
      }
    }
  }
}

fn set_ready_state<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, state: &'static str) {
  let doc = with(|host| host.realms[realm as usize].doc);
  dom_mut(|dom| dom.doc_data_mut(doc).ready_state = state);
  let target = host::node_obj(doc);
  crate::impls::events::fire(scope, target, "readystatechange", false, false);
}

pub fn load_document<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, html: &str) {
  let doc = with(|host| host.realms[realm as usize].doc);
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  delay_load(realm);
  PARSING.with(|parsing| parsing.borrow_mut().insert(realm));
  crate::html::parse_document(scope, doc, html, |scope, node, line| parser_script(scope, node, line));
  PARSING.with(|parsing| parsing.borrow_mut().remove(&realm));
  drain_script_queue(scope, realm);
  crate::impls::performance::mark_timing(realm, "domInteractive");
  set_ready_state(scope, realm, "interactive");
  let target = host::node_obj(doc);
  crate::impls::performance::mark_timing(realm, "domContentLoadedEventStart");
  crate::impls::events::fire(scope, target, "DOMContentLoaded", true, false);
  crate::impls::performance::mark_timing(realm, "domContentLoadedEventEnd");
  host::queue_task(realm, Box::new(move |scope| release_load(scope, realm)));
}

fn maybe_finish_load<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) {
  if LOADED.with(|loaded| loaded.borrow().get(&realm).copied().unwrap_or(false)) {
    return;
  }
  let ready = with(|host| {
    let doc = host.realms[realm as usize].doc;
    host.dom.doc_data(doc).ready_state
  });
  if ready == "loading" {
    return;
  }
  LOADED.with(|loaded| loaded.borrow_mut().insert(realm, true));
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  crate::impls::performance::mark_timing(realm, "domComplete");
  set_ready_state(scope, realm, "complete");
  let window = with(|host| host.realms[realm as usize].window);
  crate::impls::performance::mark_timing(realm, "loadEventStart");
  crate::impls::events::fire(scope, window, "load", false, false);
  crate::impls::performance::mark_timing(realm, "loadEventEnd");
  crate::impls::frames::child_loaded(scope, realm);
}

pub fn is_loaded(realm: RealmId) -> bool {
  LOADED.with(|loaded| loaded.borrow().get(&realm).copied().unwrap_or(false))
}

pub fn mark_loaded(realm: RealmId) {
  LOADED.with(|loaded| loaded.borrow_mut().insert(realm, true));
}
