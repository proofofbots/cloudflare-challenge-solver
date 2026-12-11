use super::util::*;
use crate::bindings::{v8_str, Kind, Throw};
use crate::dom::{NodeId, RealmId};
use crate::h;
use crate::host::{self, dom, dom_mut, with, Backing, EventData, RealmKind};
use crate::impls::Entry;
use crate::net::{self, Request};
use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
  static VIEWS: RefCell<HashMap<(RealmId, RealmId), v8::Global<v8::Object>>> = RefCell::new(HashMap::new());
  static VIEW_TEMPLATE: RefCell<Option<v8::Global<v8::ObjectTemplate>>> = const { RefCell::new(None) };
  static PENDING_VIEWS: RefCell<HashMap<(RealmId, NodeId), v8::Global<v8::Object>>> = RefCell::new(HashMap::new());
}

pub struct ViewData {
  pub viewer: RealmId,
  pub target: Option<RealmId>,
  pub frame: Option<NodeId>,
}

thread_local! {
  /// Embedded mode (local patch, see VENDORED.md): same-site frames (the
  /// player iframe) load as real documents instead of blank realms.
  static EMBEDDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_embedded(on: bool) {
  EMBEDDED.with(|flag| flag.set(on));
}

fn embedded_mode() -> bool {
  EMBEDDED.with(|flag| flag.get())
}

fn same_site_as_parent(parent: RealmId, url: &str) -> bool {
  let parent_url = with(|host| host.realms[parent as usize].url.clone());
  crate::net::same_site(&parent_url, url)
}

thread_local! {
  /// Nodes with a frame navigation already in flight (local patch): insertion
  /// steps can call frame_connected several times for one static iframe
  /// before the async response assigns its realm, spawning duplicate realms.
  static CONNECTING: RefCell<std::collections::HashSet<NodeId>> = RefCell::new(std::collections::HashSet::new());
}

pub fn isolated_host(url: &str) -> bool {
  url.starts_with("https://challenges.cloudflare.com/")
}

fn frame_url(node: NodeId) -> Option<String> {
  let (src, base) = dom(|dom| (dom.attr(node, "src").map(str::to_string), dom.doc_data(dom.node(node).doc).url.clone()));
  let src = src.filter(|src| !src.trim().is_empty())?;
  let url = crate::impls::location::resolve_url(&base, src.trim());
  if url == "about:blank" { None } else { Some(url) }
}

fn parent_realm(node: NodeId) -> Option<RealmId> {
  crate::impls::scripts::realm_of_node(node)
}

pub fn frame_connected<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId) {
  if dom(|dom| dom.node(node).element().and_then(|element| element.frame).is_some()) {
    return;
  }
  let Some(parent) = parent_realm(node) else { return };
  let url = frame_url(node);
  host::log(format!("frame connected parent {parent} src {:?}", url.as_deref().map(|url| &url[..url.len().min(100)])));
  match url {
    Some(url) if isolated_host(&url) => navigate_frame(scope, node, parent, url, true),
    Some(url) if embedded_mode() => {
      let cross_origin = !same_site_as_parent(parent, &url);
      navigate_frame(scope, node, parent, url, cross_origin);
    }
    _ => {
      let srcdoc = dom(|dom| dom.attr(node, "srcdoc").map(str::to_string));
      let realm = crate::impls::window::create_realm(scope, RealmKind::Blank, "about:blank", Some(parent), Some(node), "blank");
      let doc = with(|host| host.realms[realm as usize].doc);
      let creator_url = with(|host| host.realms[parent as usize].url.clone());
      with(|host| host.realms[realm as usize].referrer = creator_url.clone());
      dom_mut(|dom| {
        dom.node_mut(node).element_mut().unwrap().frame = Some(realm);
        let data = dom.doc_data_mut(doc);
        data.url = "about:blank".into();
        data.base_url = Some(creator_url);
        data.quirks = true;
      });
      if let Some(source) = srcdoc {
        with(|host| host.realms[realm as usize].url = "about:srcdoc".into());
        dom_mut(|dom| dom.doc_data_mut(doc).url = "about:srcdoc".into());
        crate::impls::scripts::delay_load(parent);
        host::queue_task(
          realm,
          Box::new(move |scope| {
            crate::impls::scripts::load_document(scope, realm, &source);
            host::queue_task(
              realm,
              Box::new(move |scope| {
                crate::impls::scripts::fire_element_event(scope, node, "load");
                crate::impls::scripts::release_load(scope, parent);
              }),
            );
          }),
        );
        return;
      }
      blank_document_for(doc);
      crate::impls::scripts::mark_loaded(realm);
      crate::impls::scripts::fire_element_event(scope, node, "load");
    }
  }
}

pub fn blank_document_for(doc: NodeId) {
  dom_mut(|dom| {
    let html = dom.create_element(doc, crate::dom::Ns::Html, "html", None, Vec::new());
    let head = dom.create_element(doc, crate::dom::Ns::Html, "head", None, Vec::new());
    let body = dom.create_element(doc, crate::dom::Ns::Html, "body", None, Vec::new());
    dom.insert(doc, html, None);
    dom.insert(html, head, None);
    dom.insert(html, body, None);
    dom.doc_data_mut(doc).ready_state = "complete";
    dom.mutations.clear();
    dom.inserted.clear();
  });
}

fn navigate_frame<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, parent: RealmId, url: String, cross_origin: bool) {
  // Embedded mode (local patch): player pages recreate the same iframe in a
  // watchdog loop when a check fails; reuse the live realm for that URL
  // instead of spawning (and leaking) a fresh one every retry.
  if embedded_mode() {
    let existing = with(|host| host.realms.iter().enumerate().rev().find(|(_, realm)| realm.kind == RealmKind::Frame && !realm.closed && realm.url == url).map(|(index, _)| index as RealmId));
    if let Some(existing) = existing {
      dom_mut(|dom| dom.node_mut(node).element_mut().unwrap().frame = Some(existing));
      with(|host| host.realms[existing as usize].frame_element = Some(node));
      host::log(format!("frame reused {} realm {}", &url[..url.len().min(80)], existing));
      crate::impls::scripts::fire_element_event(scope, node, "load");
      return;
    }
  }
  if !CONNECTING.with(|connecting| connecting.borrow_mut().insert(node)) {
    host::log(format!("frame connect already in flight for node {node}, skipping duplicate"));
    return;
  }
  crate::impls::scripts::delay_load(parent);
  let referrer = with(|host| host.realms[parent as usize].url.clone());
  host::log(format!("frame {} cross_origin={}", &url[..url.len().min(110)], cross_origin));
  let _ = scope;
  let request = Request { method: "GET".into(), url: url.clone(), headers: Vec::new(), body: None, context: "iframe", kind: "document", referrer: Some(referrer.clone()) };
  let requested_at = host::host_now();
  net::send(
    request,
    Box::new(move |scope, response| match response {
      Ok(response) => {
        CONNECTING.with(|connecting| connecting.borrow_mut().remove(&node));
        let html = String::from_utf8_lossy(&response.body).into_owned();
        let realm = crate::impls::window::create_realm(scope, RealmKind::Frame, &url, Some(parent), Some(node), "iframe");
        host::set_nav_start(realm, requested_at);
        with(|host| {
          host.realms[realm as usize].referrer = referrer.clone();
          host.realms[realm as usize].cross_origin_parent = cross_origin;
        });
        dom_mut(|dom| dom.node_mut(node).element_mut().unwrap().frame = Some(realm));
        crate::impls::performance::document_response(realm, &response);
        crate::impls::scripts::load_document(scope, realm, &html);
      }
      Err(error) => {
        CONNECTING.with(|connecting| connecting.borrow_mut().remove(&node));
        host::log(format!("frame load failed: {error}"));
        crate::impls::scripts::release_load(scope, parent);
      }
    }),
  );
}

pub fn child_loaded<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) {
  let (frame, parent, kind) = with(|host| (host.realms[realm as usize].frame_element, host.realms[realm as usize].parent, host.realms[realm as usize].kind));
  if kind != RealmKind::Frame {
    return;
  }
  if let Some(frame) = frame {
    crate::impls::scripts::fire_element_event(scope, frame, "load");
  }
  if let Some(parent) = parent {
    crate::impls::scripts::release_load(scope, parent);
  }
}

pub fn frame_removed<'s>(_scope: &mut v8::PinScope<'s, '_>, node: NodeId) {
  let realm = dom_mut(|dom| dom.node_mut(node).element_mut().and_then(|element| element.frame.take()));
  if let Some(realm) = realm {
    with(|host| host.realms[realm as usize].closed = true);
  }
}

pub fn frame_src_changed<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId) {
  let existing = dom(|dom| dom.node(node).element().and_then(|element| element.frame));
  if let Some(realm) = existing {
    let kind = with(|host| host.realms[realm as usize].kind);
    let reactivate = frame_url(node).map(|url| isolated_host(&url) || embedded_mode()).unwrap_or(false);
    if kind == RealmKind::Blank && reactivate {
      with(|host| host.realms[realm as usize].closed = true);
      dom_mut(|dom| dom.node_mut(node).element_mut().unwrap().frame = None);
      frame_connected(scope, node);
    }
    return;
  }
  frame_connected(scope, node);
}

fn view_template<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::ObjectTemplate> {
  if let Some(existing) = VIEW_TEMPLATE.with(|template| template.borrow().as_ref().map(|global| v8::Local::new(scope, global))) {
    return existing;
  }
  let template = v8::ObjectTemplate::new(scope);
  template.set_internal_field_count(1);
  let post = v8::FunctionTemplate::builder(view_post_message).length(1).constructor_behavior(v8::ConstructorBehavior::Throw).build(scope);
  post.set_class_name(v8_str(scope, "postMessage"));
  template.set(v8_str(scope, "postMessage").into(), post.into());
  for name in ["focus", "blur", "close"] {
    let function = v8::FunctionTemplate::builder(view_noop).length(0).constructor_behavior(v8::ConstructorBehavior::Throw).build(scope);
    function.set_class_name(v8_str(scope, name));
    template.set(v8_str(scope, name).into(), function.into());
  }
  let closed = v8::FunctionTemplate::builder(view_closed).length(0).build(scope);
  closed.set_class_name(v8_str(scope, "get closed"));
  template.set_accessor_property(v8_str(scope, "closed").into(), Some(closed), None, v8::PropertyAttribute::NONE);
  let length = v8::FunctionTemplate::builder(view_length).length(0).build(scope);
  length.set_class_name(v8_str(scope, "get length"));
  template.set_accessor_property(v8_str(scope, "length").into(), Some(length), None, v8::PropertyAttribute::NONE);
  for name in ["window", "self", "frames", "top", "parent", "opener"] {
    let getter = v8::FunctionTemplate::builder(view_relative).data(v8_str(scope, name).into()).length(0).build(scope);
    getter.set_class_name(v8_str(scope, &format!("get {name}")));
    template.set_accessor_property(v8_str(scope, name).into(), Some(getter), None, v8::PropertyAttribute::NONE);
  }
  let global = v8::Global::new(scope, template);
  VIEW_TEMPLATE.with(|stored| *stored.borrow_mut() = Some(global));
  template
}

fn make_view<'s>(scope: &mut v8::PinScope<'s, '_>, viewer: RealmId, target: Option<RealmId>, frame: Option<NodeId>) -> v8::Local<'s, v8::Object> {
  let context = host::context_of(scope, viewer);
  let scope = &mut v8::ContextScope::new(scope, context);
  let template = view_template(scope);
  let object = template.new_instance(scope).unwrap();
  let id = host::add_object(Backing::Data(Box::new(ViewData { viewer, target, frame })), viewer);
  let field = v8::Integer::new(scope, id as i32);
  object.set_internal_field(0, field.into());
  let global = v8::Global::new(scope, object);
  with(|host| host.objects[id as usize].wrapper = Some(global));
  object
}

pub fn cross_origin_view<'s>(scope: &mut v8::PinScope<'s, '_>, viewer: RealmId, target: RealmId) -> v8::Local<'s, v8::Value> {
  if let Some(existing) = VIEWS.with(|views| views.borrow().get(&(viewer, target)).map(|global| v8::Local::new(scope, global))) {
    return existing.into();
  }
  let frame = with(|host| host.realms[target as usize].frame_element);
  if let Some(frame) = frame {
    if let Some(pending) = PENDING_VIEWS.with(|views| views.borrow().get(&(viewer, frame)).map(|global| v8::Local::new(scope, global))) {
      if let Some(id) = host::obj_id(scope, pending) {
        host::data_mut::<ViewData, _>(id, |view| view.target = Some(target));
      }
      let global = v8::Global::new(scope, pending);
      VIEWS.with(|views| views.borrow_mut().insert((viewer, target), global));
      return pending.into();
    }
  }
  let object = make_view(scope, viewer, Some(target), frame);
  let global = v8::Global::new(scope, object);
  VIEWS.with(|views| views.borrow_mut().insert((viewer, target), global));
  object.into()
}

fn view_target<'s>(scope: &mut v8::PinScope<'s, '_>, this: v8::Local<'s, v8::Object>) -> Option<(RealmId, Option<RealmId>)> {
  let id = host::obj_id(scope, this)?;
  let (viewer, target, frame) = host::data_ref::<ViewData, _>(id, |view| (view.viewer, view.target, view.frame))?;
  let target = target.or_else(|| frame.and_then(|frame| dom(|dom| dom.node(frame).element().and_then(|element| element.frame))));
  Some((viewer, target))
}

fn view_post_message<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut _rv: v8::ReturnValue) {
  let Some((_, target)) = view_target(scope, args.this()) else { return };
  let source = host::realm_of_context(scope);
  let options = args.get(1);
  let target_origin = if options.is_object() { dict_string(scope, options, "targetOrigin").unwrap_or_else(|| "/".into()) } else if options.is_undefined() { "/".into() } else { options.to_rust_string_lossy(scope) };
  if let Some(target) = target {
    if let Err(error) = post_message(scope, source, target, args.get(0), &target_origin) {
      crate::bindings::throw(scope, error);
    }
  }
}

fn view_noop<'s, 'i>(_scope: &mut v8::PinScope<'s, 'i>, _args: v8::FunctionCallbackArguments<'s>, _rv: v8::ReturnValue) {}

fn view_closed<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
  let closed = view_target(scope, args.this()).and_then(|(_, target)| target).map(|target| with(|host| host.realms[target as usize].closed)).unwrap_or(false);
  rv.set_bool(closed);
}

fn view_length<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
  let length = view_target(scope, args.this()).and_then(|(_, target)| target).map(|target| crate::impls::window::child_realms(target).len()).unwrap_or(0);
  rv.set_uint32(length as u32);
}

fn view_relative<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue) {
  let name = args.data().to_rust_string_lossy(scope);
  let Some((viewer, target)) = view_target(scope, args.this()) else { return };
  let Some(target) = target else {
    rv.set(args.this().into());
    return;
  };
  let related = match name.as_str() {
    "top" => {
      let mut top = target;
      while let Some(parent) = with(|host| host.realms[top as usize].parent) {
        top = parent;
      }
      Some(top)
    }
    "parent" => Some(with(|host| host.realms[target as usize].parent).unwrap_or(target)),
    "opener" => None,
    _ => Some(target),
  };
  match related {
    Some(related) => {
      let value = crate::impls::window::window_view(scope, viewer, related);
      rv.set(value);
    }
    None => rv.set_null(),
  }
}

fn origin_matches(target_origin: &str, source_origin: &str, realm_origin: &str) -> Result<bool, Throw> {
  match target_origin {
    "*" => Ok(true),
    "/" => Ok(source_origin == realm_origin),
    other => {
      if !other.contains("://") {
        return Err(Throw::Dom("SyntaxError", format!("Failed to execute 'postMessage' on 'Window': Invalid target origin '{other}' in a call to 'postMessage'.")));
      }
      Ok(crate::impls::window::origin_of(other) == realm_origin)
    }
  }
}

pub fn post_message<'s>(scope: &mut v8::PinScope<'s, '_>, source: RealmId, target: RealmId, data: v8::Local<'s, v8::Value>, target_origin: &str) -> Result<(), Throw> {
  let (source_origin, realm_origin, closed) = with(|host| (host.realms[source as usize].origin.clone(), host.realms[target as usize].origin.clone(), host.realms[target as usize].closed));
  let copy = clone_value(scope, data, target)?;
  if closed || !origin_matches(target_origin, &source_origin, &realm_origin)? {
    host::log(format!("message dropped {source}->{target} origin {target_origin}"));
    return Ok(());
  }
  let copy = v8::Global::new(scope, copy);
  if host::with(|host| host.log) {
    let summary = {
      let local = v8::Local::new(scope, &copy);
      local.to_object(scope).filter(|_| local.is_object()).and_then(|object| get_prop(scope, object, "event")).map(|value| value.to_rust_string_lossy(scope)).unwrap_or_default()
    };
    host::log(format!("message {source}->{target} event={summary}"));
  }
  crate::impls::trace::message(scope, source, target, &copy);
  host::queue_task(
    target,
    Box::new(move |scope| {
      let stamp = host::realm_now(target);
      let mut event = EventData::new("message", false, false, true, stamp);
      event.data = Some(copy);
      event.origin = source_origin;
      let view = crate::impls::window::window_view(scope, target, source);
      event.source = Some(v8::Global::new(scope, view));
      let (event_id, _) = crate::impls::events::create_event(scope, target, "MessageEvent", event);
      let window = with(|host| host.realms[target as usize].window);
      crate::impls::events::dispatch(scope, window, event_id);
    }),
  );
  Ok(())
}

fn clone_error(kind: &str) -> Throw {
  Throw::Dom("DataCloneError", format!("Failed to execute 'postMessage' on 'Window': {kind} could not be cloned."))
}

pub fn clone_value<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>, target: RealmId) -> Result<v8::Local<'s, v8::Value>, Throw> {
  let context = host::context_of(scope, target);
  let mut seen: Vec<(v8::Local<'s, v8::Value>, v8::Local<'s, v8::Value>)> = Vec::new();
  let scope = &mut v8::ContextScope::new(scope, context);
  clone_inner(scope, value, &mut seen)
}

fn clone_inner<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>, seen: &mut Vec<(v8::Local<'s, v8::Value>, v8::Local<'s, v8::Value>)>) -> Result<v8::Local<'s, v8::Value>, Throw> {
  if value.is_null_or_undefined() || value.is_boolean() || value.is_number() || value.is_string() || value.is_big_int() {
    return Ok(value);
  }
  if value.is_symbol() {
    return Err(clone_error("Symbol()"));
  }
  if value.is_function() {
    let text = value.to_rust_string_lossy(scope);
    return Err(clone_error(&text));
  }
  if let Some((_, copy)) = seen.iter().find(|(original, _)| *original == value) {
    return Ok(*copy);
  }
  if value.is_date() {
    let date = v8::Local::<v8::Date>::try_from(value).unwrap();
    let copy = v8::Date::new(scope, date.value_of()).unwrap();
    return Ok(copy.into());
  }
  if value.is_array_buffer() {
    let buffer = v8::Local::<v8::ArrayBuffer>::try_from(value).unwrap();
    let bytes = buffer_bytes(buffer);
    let copy = new_array_buffer(scope, &bytes);
    seen.push((value, copy.into()));
    return Ok(copy.into());
  }
  if value.is_array_buffer_view() {
    let view = v8::Local::<v8::ArrayBufferView>::try_from(value).unwrap();
    let mut bytes = vec![0u8; view.byte_length()];
    view.copy_contents(&mut bytes);
    let buffer = new_array_buffer(scope, &bytes);
    let length = bytes.len();
    let copy: v8::Local<v8::Value> = if value.is_uint8_array() {
      v8::Uint8Array::new(scope, buffer, 0, length).unwrap().into()
    } else if value.is_uint8_clamped_array() {
      v8::Uint8ClampedArray::new(scope, buffer, 0, length).unwrap().into()
    } else if value.is_int8_array() {
      v8::Int8Array::new(scope, buffer, 0, length).unwrap().into()
    } else if value.is_uint16_array() {
      v8::Uint16Array::new(scope, buffer, 0, length / 2).unwrap().into()
    } else if value.is_int16_array() {
      v8::Int16Array::new(scope, buffer, 0, length / 2).unwrap().into()
    } else if value.is_uint32_array() {
      v8::Uint32Array::new(scope, buffer, 0, length / 4).unwrap().into()
    } else if value.is_int32_array() {
      v8::Int32Array::new(scope, buffer, 0, length / 4).unwrap().into()
    } else if value.is_float32_array() {
      v8::Float32Array::new(scope, buffer, 0, length / 4).unwrap().into()
    } else if value.is_float64_array() {
      v8::Float64Array::new(scope, buffer, 0, length / 8).unwrap().into()
    } else {
      v8::DataView::new(scope, buffer, 0, length).into()
    };
    seen.push((value, copy));
    return Ok(copy);
  }
  if value.is_reg_exp() {
    let source = value.to_rust_string_lossy(scope);
    let (pattern, flags) = match (source.find('/'), source.rfind('/')) {
      (Some(0), Some(end)) if end > 0 => (source[1..end].to_string(), source[end + 1..].to_string()),
      _ => (source.clone(), String::new()),
    };
    let mut parsed = v8::RegExpCreationFlags::empty();
    for flag in flags.chars() {
      parsed |= match flag {
        'g' => v8::RegExpCreationFlags::GLOBAL,
        'i' => v8::RegExpCreationFlags::IGNORE_CASE,
        'm' => v8::RegExpCreationFlags::MULTILINE,
        's' => v8::RegExpCreationFlags::DOT_ALL,
        'u' => v8::RegExpCreationFlags::UNICODE,
        'y' => v8::RegExpCreationFlags::STICKY,
        _ => v8::RegExpCreationFlags::empty(),
      };
    }
    let pattern = v8_str(scope, &pattern);
    let copy = v8::RegExp::new(scope, pattern, parsed).ok_or(Throw::Pending)?;
    return Ok(copy.into());
  }
  if value.is_map() {
    let map = v8::Local::<v8::Map>::try_from(value).unwrap();
    let copy = v8::Map::new(scope);
    seen.push((value, copy.into()));
    let entries = map.as_array(scope);
    let mut index = 0;
    while index + 1 < entries.length() {
      let key = entries.get_index(scope, index).unwrap();
      let item = entries.get_index(scope, index + 1).unwrap();
      let key = clone_inner(scope, key, seen)?;
      let item = clone_inner(scope, item, seen)?;
      copy.set(scope, key, item);
      index += 2;
    }
    return Ok(copy.into());
  }
  if value.is_set() {
    let set = v8::Local::<v8::Set>::try_from(value).unwrap();
    let copy = v8::Set::new(scope);
    seen.push((value, copy.into()));
    let entries = set.as_array(scope);
    for index in 0..entries.length() {
      let item = entries.get_index(scope, index).unwrap();
      let item = clone_inner(scope, item, seen)?;
      copy.add(scope, item);
    }
    return Ok(copy.into());
  }
  if value.is_array() {
    let array = v8::Local::<v8::Array>::try_from(value).unwrap();
    let copy = v8::Array::new(scope, array.length() as i32);
    seen.push((value, copy.into()));
    for index in 0..array.length() {
      if let Some(item) = array.get_index(scope, index) {
        let item = clone_inner(scope, item, seen)?;
        copy.set_index(scope, index, item);
      }
    }
    return Ok(copy.into());
  }
  if value.is_native_error() {
    let object = value.to_object(scope).unwrap();
    let message = get_prop(scope, object, "message").map(|value| value.to_rust_string_lossy(scope)).unwrap_or_default();
    let message = v8_str(scope, &message);
    let copy = v8::Exception::error(scope, message);
    return Ok(copy);
  }
  let object = value.to_object(scope).ok_or(Throw::Pending)?;
  if object.internal_field_count() > 0 {
    return Err(clone_error("#<Object>"));
  }
  let copy = v8::Object::new(scope);
  seen.push((value, copy.into()));
  let names = object.get_own_property_names(scope, v8::GetPropertyNamesArgs { mode: v8::KeyCollectionMode::OwnOnly, property_filter: v8::PropertyFilter::ONLY_ENUMERABLE | v8::PropertyFilter::SKIP_SYMBOLS, index_filter: v8::IndexFilter::IncludeIndices, key_conversion: v8::KeyConversionMode::KeepNumbers }).ok_or(Throw::Pending)?;
  for index in 0..names.length() {
    let key = names.get_index(scope, index).unwrap();
    let item = object.get(scope, key).ok_or(Throw::Pending)?;
    let item = clone_inner(scope, item, seen)?;
    copy.set(scope, key, item);
  }
  Ok(copy.into())
}

pub fn buffer_bytes(buffer: v8::Local<v8::ArrayBuffer>) -> Vec<u8> {
  let length = buffer.byte_length();
  let Some(data) = buffer.data() else { return Vec::new() };
  unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, length).to_vec() }
}

pub fn new_array_buffer<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> v8::Local<'s, v8::ArrayBuffer> {
  let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes.to_vec()).make_shared();
  v8::ArrayBuffer::with_backing_store(scope, &store)
}

h!(content_window(scope, args, rv) {
  let node = host::this_node(scope, args)?;
  let viewer = host::realm_of_context(scope);
  let frame = dom(|dom| dom.node(node).element().and_then(|element| element.frame));
  match frame {
    Some(realm) if !with(|host| host.realms[realm as usize].closed) => {
      let value = crate::impls::window::window_view(scope, viewer, realm);
      rv.set(value);
    }
    _ => {
      let connected = dom(|dom| dom.is_connected(node));
      let pending = frame_url(node).filter(|url| isolated_host(url)).is_some();
      if connected && pending {
        let existing = PENDING_VIEWS.with(|views| views.borrow().get(&(viewer, node)).map(|global| v8::Local::new(scope, global)));
        let object = match existing {
          Some(object) => object,
          None => {
            let object = make_view(scope, viewer, None, Some(node));
            let global = v8::Global::new(scope, object);
            PENDING_VIEWS.with(|views| views.borrow_mut().insert((viewer, node), global));
            object
          }
        };
        rv.set(object.into());
      } else {
        rv.set_null();
      }
    }
  }
  Ok(())
});

h!(content_document(scope, args, rv) {
  let node = host::this_node(scope, args)?;
  let viewer = host::realm_of_context(scope);
  let frame = dom(|dom| dom.node(node).element().and_then(|element| element.frame));
  let doc = frame.filter(|realm| with(|host| !host.realms[*realm as usize].closed && host.realms[*realm as usize].origin == host.realms[viewer as usize].origin)).map(|realm| with(|host| host.realms[realm as usize].doc));
  set_node(scope, rv, doc)
});

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  vec![("HTMLIFrameElement", "contentWindow", Get, content_window), ("HTMLIFrameElement", "contentDocument", Get, content_document)]
}
