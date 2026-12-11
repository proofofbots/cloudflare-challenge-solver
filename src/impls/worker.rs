use super::util::*;
use crate::bindings::{self, v8_str, Kind, Throw};
use crate::dom::{ObjId, RealmId};
use crate::h;
use crate::host::{self, with, Backing, EventData, Realm, RealmKind};
use crate::impls::Entry;
use std::collections::HashMap;
use std::time::Instant;

thread_local! {
  static BATCHES: std::cell::RefCell<HashMap<u64, usize>> = std::cell::RefCell::new(HashMap::new());
}

pub struct WorkerData {
  pub owner: RealmId,
  pub realm: Option<RealmId>,
  pub inbox: Vec<v8::Global<v8::Value>>,
  pub terminated: bool,
  pub url: String,
  pub threaded: bool,
  pub module: bool,
  pub name: String,
}

fn create_worker_realm<'s>(scope: &mut v8::PinScope<'s, '_>, owner: RealmId, url: &str, worker: ObjId) -> RealmId {
  let global_iface = bindings::iface_id("DedicatedWorkerGlobalScope").expect("DedicatedWorkerGlobalScope interface");
  let global_template = bindings::template(scope, global_iface).instance_template(scope);
  let context = v8::Context::new(scope, v8::ContextOptions { global_template: Some(global_template), ..Default::default() });
  let realm = with(|host| host.realms.len() as RealmId);
  let worker_name = host::data_ref::<WorkerData, _>(worker, |data| data.name.clone()).unwrap_or_default();
  let origin = with(|host| host.realms[owner as usize].origin.clone());
  let doc = host::dom_mut(|dom| dom.create_document(Some(realm), url, true));
  let window = host::add_object(Backing::Window(realm), realm);
  let global_context = v8::Global::new(scope, context);
  let time_origin = host::now_epoch_ms();
  let nav_start = host::host_now();
  with(|host| {
    host.realms.push(Realm { context: global_context, doc, window, kind: RealmKind::Worker, url: url.to_string(), origin, parent: Some(owner), frame_element: None, cross_origin_parent: false, time_origin, started: Instant::now(), nav_start, singletons: HashMap::new(), name: worker_name, closed: false, label: "worker", storage: HashMap::new(), cookies: Vec::new(), referrer: String::new() });
    host.misc.entry("worker-owners").or_insert_with(|| Box::new(Vec::<(RealmId, ObjId)>::new())).downcast_mut::<Vec<(RealmId, ObjId)>>().unwrap().push((realm, worker));
  });
  let scope = &mut v8::ContextScope::new(scope, context);
  let token = crate::impls::window::security_token(scope, &with(|host| host.realms[realm as usize].origin.clone()));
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

fn worker_owner(realm: RealmId) -> Option<ObjId> {
  with(|host| host.misc.get("worker-owners").and_then(|value| value.downcast_ref::<Vec<(RealmId, ObjId)>>()).and_then(|owners| owners.iter().find(|(worker, _)| *worker == realm).map(|(_, owner)| *owner)))
}

fn deliver_to_worker(realm: RealmId, data: v8::Global<v8::Value>) {
  host::log(format!("message to worker realm {realm}"));
  host::queue_task(
    realm,
    Box::new(move |scope| {
      if with(|host| host.realms[realm as usize].closed) {
        return;
      }
      let stamp = crate::impls::performance::now(realm);
      let mut event = EventData::new("message", false, false, true, stamp);
      event.data = Some(data);
      let (event_id, _) = crate::impls::events::create_event(scope, realm, "MessageEvent", event);
      let target = with(|host| host.realms[realm as usize].window);
      crate::impls::events::dispatch(scope, target, event_id);
    }),
  );
}

fn start<'s>(scope: &mut v8::PinScope<'s, '_>, worker: ObjId, source: String) {
  let Some((owner, url, terminated, module)) = host::data_ref::<WorkerData, _>(worker, |data| (data.owner, data.url.clone(), data.terminated, data.module)) else { return };
  if terminated {
    return;
  }
  let realm = create_worker_realm(scope, owner, &url, worker);
  host::log(format!("worker started realm {realm} {} bytes", source.len()));
  if module {
    crate::impls::scripts::load_and_evaluate_module(scope, realm, &url, Some(source));
  } else {
    host::run_script(scope, realm, &source, &url, 0, 0);
  }
  let inbox = host::data_mut::<WorkerData, _>(worker, |data| {
    data.realm = Some(realm);
    std::mem::take(&mut data.inbox)
  })
  .unwrap_or_default();
  for message in inbox {
    let copy = {
      let local = v8::Local::new(scope, &message);
      match crate::impls::frames::clone_value(scope, local, realm) {
        Ok(copy) => v8::Global::new(scope, copy),
        Err(_) => continue,
      }
    };
    deliver_to_worker(realm, copy);
  }
}

h!(worker_constructor(scope, args, rv) {
  need(args, 1, "", "Worker").map_err(|_| Throw::Type("Failed to construct 'Worker': 1 argument required, but only 0 present.".into()))?;
  let url = arg_string(scope, args, 0)?;
  let owner = host::realm_of_context(scope);
  let base = with(|host| host.realms[owner as usize].url.clone());
  let resolved = if url.starts_with("blob:") { url.clone() } else { crate::impls::location::resolve_url(&base, &url) };
  let blob = crate::impls::misc::blob_url_content(&resolved);
  if blob.is_none() && !resolved.starts_with("http") {
    return Err(Throw::Dom("SecurityError", format!("Failed to construct 'Worker': Script at '{resolved}' cannot be accessed from origin '{}'.", with(|host| host.realms[owner as usize].origin.clone()))));
  }
  // Only embedded mode may inspect the options object: on challenge pages
  // the precursor wraps options in anti-tamper proxies that fail the solve
  // when a host reads properties it does not expect.
  let (module, worker_name) = if crate::impls::scripts::module_enabled() {
    let options = args.get(1).to_object(scope);
    let module = options.and_then(|options| get_prop(scope, options, "type")).map(|value| value.to_rust_string_lossy(scope) == "module").unwrap_or(false);
    let worker_name = options.and_then(|options| get_prop(scope, options, "name")).map(|value| value.to_rust_string_lossy(scope)).unwrap_or_default();
    (module, worker_name)
  } else {
    (false, String::new())
  };
  let id = host::adopt_this(scope, args.this(), Backing::Data(Box::new(WorkerData { owner, realm: None, inbox: Vec::new(), terminated: false, url: resolved.clone(), threaded: false, module, name: worker_name })));
  host::log(format!("worker created {}", &resolved[..resolved.len().min(90)]));
  match blob {
    Some((bytes, _)) => {
      let source = String::from_utf8_lossy(&bytes).into_owned();
      let batch = crate::runtime::task_seq();
      BATCHES.with(|batches| *batches.borrow_mut().entry(batch).or_insert(0) += 1);
      let url = resolved.clone();
      host::queue_task(
        owner,
        Box::new(move |scope| {
          let parallel = std::env::var("CF_NO_THREADS").is_err() && std::env::var("CF_THREAD_ALL").is_ok() || std::env::var("CF_NO_THREADS").is_err() && BATCHES.with(|batches| batches.borrow().get(&batch).copied().unwrap_or(0)) >= 2;
          match crate::net::backend().filter(|_| parallel) {
            Some(outgoing) => {
              let origin = with(|host| host.realms[owner as usize].origin.clone());
              let isolated = crate::impls::window::cross_origin_isolated(owner);
              if host::data_ref::<WorkerData, _>(id, |data| data.terminated).unwrap_or(true) {
                return;
              }
              let queued = host::data_mut::<WorkerData, _>(id, |data| {
                data.threaded = true;
                std::mem::take(&mut data.inbox)
              })
              .unwrap_or_default();
              let (is_module, worker_name) = host::data_ref::<WorkerData, _>(id, |data| (data.module, data.name.clone())).unwrap_or((false, String::new()));
              crate::impls::worker_thread::spawn(id, url, origin, isolated, is_module, worker_name, source, outgoing);
              for message in queued {
                let local = v8::Local::new(scope, &message);
                if let Some(bytes) = crate::impls::worker_thread::serialize(scope, local) {
                  crate::impls::worker_thread::send(id, crate::impls::worker_thread::ToWorker::Message(bytes));
                }
              }
            }
            None => start(scope, id, source),
          }
        }),
      );
    }
    None => {
      let label = with(|host| host.realms[owner as usize].label);
      let request = crate::net::Request { method: "GET".into(), url: resolved, headers: Vec::new(), body: None, context: label, kind: "script", referrer: Some(base) };
      crate::net::send(
        request,
        Box::new(move |scope, response| {
          if let Ok(response) = response {
            let source = String::from_utf8_lossy(&response.body).into_owned();
            start(scope, id, source);
          }
        }),
      );
    }
  }
  Ok(())
});

h!(worker_post_message(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  need(args, 1, "postMessage", "Worker")?;
  let (realm, terminated, threaded) = host::data_ref::<WorkerData, _>(id, |data| (data.realm, data.terminated, data.threaded)).ok_or(Throw::Type("Illegal invocation".into()))?;
  if terminated {
    return Ok(());
  }
  if threaded {
    let bytes = crate::impls::worker_thread::serialize(scope, args.get(0)).ok_or(Throw::Pending)?;
    crate::impls::worker_thread::send(id, crate::impls::worker_thread::ToWorker::Message(bytes));
    return Ok(());
  }
  match realm {
    Some(realm) => {
      let copy = crate::impls::frames::clone_value(scope, args.get(0), realm)?;
      let copy = v8::Global::new(scope, copy);
      deliver_to_worker(realm, copy);
    }
    None => {
      let owner = host::realm_of_context(scope);
      let copy = crate::impls::frames::clone_value(scope, args.get(0), owner)?;
      let copy = v8::Global::new(scope, copy);
      host::data_mut::<WorkerData, _>(id, |data| data.inbox.push(copy));
    }
  }
  Ok(())
});

h!(worker_terminate(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  crate::impls::worker_thread::terminate(id);
  let realm = host::data_mut::<WorkerData, _>(id, |data| {
    data.terminated = true;
    data.inbox.clear();
    data.realm
  })
  .flatten();
  if let Some(realm) = realm {
    with(|host| host.realms[realm as usize].closed = true);
  }
  Ok(())
});

h!(global_post_message(scope, args, rv) {
  need(args, 1, "postMessage", "DedicatedWorkerGlobalScope")?;
  if crate::impls::worker_thread::post_to_owner(scope, args.get(0)).is_some() {
    return Ok(());
  }
  let realm = crate::impls::window::this_realm(scope, args);
  let Some(worker) = worker_owner(realm) else { return Ok(()) };
  let owner = with(|host| host.objects[worker as usize].realm);
  let copy = crate::impls::frames::clone_value(scope, args.get(0), owner)?;
  let copy = v8::Global::new(scope, copy);
  host::log(format!("message from worker realm {realm}"));
  host::queue_task(
    owner,
    Box::new(move |scope| {
      if host::data_ref::<WorkerData, _>(worker, |data| data.terminated).unwrap_or(true) {
        return;
      }
      let stamp = crate::impls::performance::now(owner);
      let mut event = EventData::new("message", false, false, true, stamp);
      event.data = Some(copy);
      let (event_id, _) = crate::impls::events::create_event(scope, owner, "MessageEvent", event);
      crate::impls::events::dispatch(scope, worker, event_id);
    }),
  );
  Ok(())
});

h!(global_close(scope, args, rv) {
  let realm = crate::impls::window::this_realm(scope, args);
  with(|host| host.realms[realm as usize].closed = true);
  Ok(())
});

h!(global_self(scope, args, rv) {
  let realm = crate::impls::window::this_realm(scope, args);
  rv.set(crate::impls::window::window_value(scope, realm));
  Ok(())
});

h!(global_location(scope, args, rv) {
  let realm = crate::impls::window::this_realm(scope, args);
  let object = crate::impls::window::singleton(scope, realm, "location", "WorkerLocation", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

h!(global_navigator(scope, args, rv) {
  let realm = crate::impls::window::this_realm(scope, args);
  let iface = bindings::iface_id_in("WorkerNavigator", true).map(bindings::iface_name).unwrap_or("WorkerNavigator");
  let object = crate::impls::window::singleton(scope, realm, "navigator", iface, || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

h!(import_scripts(scope, args, rv) {
  Err(Throw::Dom("NetworkError", "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script failed to load.".into()))
});

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  let _ = v8_str;
  vec![
    ("Worker", "constructor", Construct, worker_constructor),
    ("Worker", "postMessage", Method, worker_post_message),
    ("Worker", "terminate", Method, worker_terminate),
    ("DedicatedWorkerGlobalScope", "postMessage", Method, global_post_message),
    ("DedicatedWorkerGlobalScope", "close", Method, global_close),
    ("WorkerGlobalScope", "self", Get, global_self),
    ("WorkerGlobalScope", "location", Get, global_location),
    ("WorkerGlobalScope", "navigator", Get, global_navigator),
    ("WorkerGlobalScope", "importScripts", Method, import_scripts),
  ]
}
