use crate::bindings;
use crate::dom::{ObjId, RealmId};
use crate::host::{self, with, Backing, EventData, Realm, RealmKind};
use crate::net::{self, Event};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use v8::{ValueDeserializerHelper, ValueSerializerHelper};

pub enum ToWorker {
  Message(Vec<u8>),
  Terminate,
}

struct Serializer;

impl v8::ValueSerializerImpl for Serializer {
  fn throw_data_clone_error<'s>(&self, scope: &mut v8::PinScope<'s, '_>, message: v8::Local<'s, v8::String>) {
    let text = message.to_rust_string_lossy(scope);
    let error = crate::impls::dom_exception(scope, "DataCloneError", &text);
    scope.throw_exception(error);
  }
}

struct Deserializer;

impl v8::ValueDeserializerImpl for Deserializer {}

pub fn serialize<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Option<Vec<u8>> {
  let serializer = v8::ValueSerializer::new(scope, Box::new(Serializer));
  serializer.write_header();
  let context = scope.get_current_context();
  serializer.write_value(context, value)?;
  Some(serializer.release())
}

pub fn deserialize<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Option<v8::Local<'s, v8::Value>> {
  let deserializer = v8::ValueDeserializer::new(scope, Box::new(Deserializer), bytes);
  let context = scope.get_current_context();
  deserializer.read_header(context)?;
  deserializer.read_value(context)
}

thread_local! {
  static LINK: RefCell<Option<(Sender<Event>, ObjId)>> = const { RefCell::new(None) };
  static ACTIVE: Cell<usize> = const { Cell::new(0) };
  static THREADS: RefCell<HashMap<ObjId, Sender<ToWorker>>> = RefCell::new(HashMap::new());
}

fn debug_dump<'s>(scope: &mut v8::PinScope<'s, '_>, worker: ObjId, direction: &str, value: v8::Local<'s, v8::Value>) {
  let Ok(directory) = std::env::var("CF_DUMP_WORKERS") else { return };
  let text = v8::json::stringify(scope, value).map(|text| text.to_rust_string_lossy(scope)).unwrap_or_else(|| "<unserializable>".into());
  use std::io::Write;
  if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{directory}/worker-{worker}.messages")) {
    let _ = writeln!(file, "{direction} {text}");
  }
}

pub fn active() -> usize {
  ACTIVE.with(|active| active.get())
}

pub fn post_to_owner<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Option<bool> {
  let link = LINK.with(|link| link.borrow().as_ref().map(|(sender, worker)| (sender.clone(), *worker)))?;
  debug_dump(scope, link.1, "out", value);
  let Some(bytes) = serialize(scope, value) else { return Some(false) };
  let _ = link.0.send(Event::WorkerMessage(link.1, bytes));
  Some(true)
}

pub fn deliver_to_owner<'s>(scope: &mut v8::PinScope<'s, '_>, worker: ObjId, bytes: &[u8]) {
  if host::data_ref::<crate::impls::worker::WorkerData, _>(worker, |data| data.terminated).unwrap_or(true) {
    return;
  }
  let realm = with(|host| host.objects[worker as usize].realm);
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  let Some(value) = deserialize(scope, bytes) else { return };
  let stamp = crate::impls::performance::now(realm);
  let mut event = EventData::new("message", false, false, true, stamp);
  event.data = Some(v8::Global::new(scope, value));
  let (event_id, _) = crate::impls::events::create_event(scope, realm, "MessageEvent", event);
  crate::impls::events::dispatch(scope, worker, event_id);
}

pub fn send(worker: ObjId, message: ToWorker) -> bool {
  THREADS.with(|threads| threads.borrow().get(&worker).map(|sender| sender.send(message).is_ok()).unwrap_or(false))
}

pub fn terminate(worker: ObjId) {
  if THREADS.with(|threads| threads.borrow_mut().remove(&worker)).map(|sender| sender.send(ToWorker::Terminate)).is_some() {
    ACTIVE.with(|active| active.set(active.get().saturating_sub(1)));
  }
}

pub fn spawn(worker: ObjId, url: String, origin: String, isolated: bool, module: bool, name: String, source: String, backend: net::Backend) {
  let session = crate::session::current();
  let (to_worker, inbox) = channel::<ToWorker>();
  let to_owner = net::response_sender();
  THREADS.with(|threads| threads.borrow_mut().insert(worker, to_worker));
  ACTIVE.with(|active| active.set(active.get() + 1));
  std::thread::Builder::new()
    .stack_size(16 * 1024 * 1024)
    .spawn(move || {
      crate::session::enter(session);
      run(worker, url, origin, isolated, module, name, source, backend, to_owner, inbox)
    })
    .expect("worker thread");
}

#[allow(clippy::too_many_arguments)]
fn run(worker: ObjId, url: String, origin: String, isolated: bool, module: bool, name: String, source: String, backend: net::Backend, to_owner: Sender<Event>, inbox: Receiver<ToWorker>) {
  LINK.with(|link| *link.borrow_mut() = Some((to_owner, worker)));
  let begun = Instant::now();
  if module {
    crate::impls::scripts::set_module_enabled(true);
    crate::impls::scripts::set_dynamic_import_enabled(true);
  }
  let isolate = &mut crate::solve::new_isolate();
  isolate.set_microtasks_policy(v8::MicrotasksPolicy::Auto);
  isolate.set_modify_code_generation_from_strings_callback(crate::impls::trusted_types::modify_code_generation);
  v8::scope!(let scope, isolate);
  let bootstrap = v8::Context::new(scope, Default::default());
  let scope = &mut v8::ContextScope::new(scope, bootstrap);
  net::response_sender_new();
  net::install(backend);
  let realm = create_realm(scope, &url, &origin, isolated, &name);
  let created = begun.elapsed().as_secs_f64() * 1000.0;
  if let Ok(directory) = std::env::var("CF_DUMP_WORKERS") {
    let _ = std::fs::write(format!("{directory}/worker-{worker}.js"), &source);
  }
  if module {
    crate::impls::scripts::load_and_evaluate_module(scope, realm, &url, Some(source));
  } else {
    host::run_script(scope, realm, &source, &url, 0, 0);
  }
  host::log(format!("worker thread {worker} ready: realm {created:.1} ms, script {:.1} ms", begun.elapsed().as_secs_f64() * 1000.0));
  loop {
    loop {
      match inbox.try_recv() {
        Ok(ToWorker::Message(bytes)) => {
          host::log(format!("worker thread {worker} message at {:.1} ms", begun.elapsed().as_secs_f64() * 1000.0));
          deliver(realm, bytes)
        }
        Ok(ToWorker::Terminate) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
        Err(std::sync::mpsc::TryRecvError::Empty) => break,
      }
    }
    if with(|host| host.realms[realm as usize].closed) || crate::session::current_halted() {
      return;
    }
    crate::runtime::run_until(scope, Instant::now() + Duration::from_millis(5), || false);
    let idle = with(|host| host.tasks.is_empty() && host.timers.is_empty()) && net::pending() == 0;
    if idle {
      match inbox.recv_timeout(Duration::from_millis(50)) {
        Ok(ToWorker::Message(bytes)) => deliver(realm, bytes),
        Ok(ToWorker::Terminate) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
      }
    }
  }
}

fn deliver(realm: RealmId, bytes: Vec<u8>) {
  host::queue_task(
    realm,
    Box::new(move |scope| {
      let Some(value) = deserialize(scope, &bytes) else { return };
      if let Some((_, worker)) = LINK.with(|link| link.borrow().clone()) {
        debug_dump(scope, worker, "in", value);
      }
      if crate::impls::pow::enabled() && value.is_string() {
        let code = value.to_rust_string_lossy(scope);
        if let Some(job) = crate::impls::pow::parse(&code) {
          let context = host::context_of(scope, realm);
          let scope = &mut v8::ContextScope::new(scope, context);
          crate::impls::pow::run(scope, &job);
          return;
        }
      }
      let stamp = crate::impls::performance::now(realm);
      let mut event = EventData::new("message", false, false, true, stamp);
      event.data = Some(v8::Global::new(scope, value));
      let (event_id, _) = crate::impls::events::create_event(scope, realm, "MessageEvent", event);
      let target = with(|host| host.realms[realm as usize].window);
      crate::impls::events::dispatch(scope, target, event_id);
    }),
  );
}

fn create_realm<'s>(scope: &mut v8::PinScope<'s, '_>, url: &str, origin: &str, isolated: bool, name: &str) -> RealmId {
  let global_iface = bindings::iface_id("DedicatedWorkerGlobalScope").expect("DedicatedWorkerGlobalScope interface");
  let global_template = bindings::template(scope, global_iface).instance_template(scope);
  let context = v8::Context::new(scope, v8::ContextOptions { global_template: Some(global_template), ..Default::default() });
  let realm = 0;
  let doc = host::dom_mut(|dom| dom.create_document(Some(realm), url, true));
  let window = host::add_object(Backing::Window(realm), realm);
  let global_context = v8::Global::new(scope, context);
  let time_origin = host::now_epoch_ms();
  let nav_start = host::host_now();
  with(|host| {
    host.realms.push(Realm { context: global_context, doc, window, kind: RealmKind::Worker, url: url.to_string(), origin: origin.to_string(), parent: None, frame_element: None, cross_origin_parent: false, time_origin, started: Instant::now(), nav_start, singletons: HashMap::new(), name: name.to_string(), closed: false, label: "worker", storage: HashMap::new(), cookies: Vec::new(), referrer: String::new() });
    host.misc.insert("worker-isolated", Box::new(isolated));
  });
  let scope = &mut v8::ContextScope::new(scope, context);
  let token = crate::impls::window::security_token(scope, origin);
  context.set_security_token(token);
  context.set_allow_generation_from_strings(false);
  let global = context.global(scope);
  let field = v8::Integer::new(scope, window as i32);
  if global.internal_field_count() > 0 {
    global.set_internal_field(0, field.into());
  }
  let global_handle = v8::Global::new(scope, global);
  with(|host| host.objects[window as usize].wrapper = Some(global_handle));
  bindings::install_globals(scope, global, true);
  realm
}
