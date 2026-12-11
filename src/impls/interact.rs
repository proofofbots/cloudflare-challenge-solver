use crate::dom::{NodeId, RealmId};
use crate::host::{self, dom, with, EventData, MouseData};
use crate::net::{self, Request};

pub struct Navigation {
  pub url: String,
  pub status: Option<u16>,
  pub protocol: String,
  pub body: Vec<u8>,
  pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Navigated {
  pub status: u16,
  pub protocol: String,
  pub url: String,
  pub headers: Vec<(String, String)>,
  pub body: Vec<u8>,
}

#[derive(Clone, Copy)]
pub struct Geometry {
  pub client_x: f64,
  pub client_y: f64,
  pub screen_offset_x: f64,
  pub screen_offset_y: f64,
  pub target_left: f64,
  pub target_top: f64,
}

pub const DEFAULT_GEOMETRY: Geometry = Geometry { client_x: 91.0, client_y: 32.0, screen_offset_x: 245.0, screen_offset_y: 457.0, target_left: 9.0, target_top: 20.5 };

fn mouse(geometry: &Geometry, x: f64, y: f64, buttons: u16, detail: i32, movement: (f64, f64)) -> MouseData {
  MouseData {
    screen_x: x + geometry.screen_offset_x,
    screen_y: y + geometry.screen_offset_y,
    client_x: x,
    client_y: y,
    button: 0,
    buttons,
    detail,
    pointer_id: 1,
    pointer_type: "mouse".into(),
    width: 1.0,
    height: 1.0,
    pressure: if buttons > 0 { 0.5 } else { 0.0 },
    is_primary: true,
    movement_x: movement.0,
    movement_y: movement.1,
    offset: Some(((x - geometry.target_left).ceil() + 1.0, (y - geometry.target_top).round())),
    layer: Some(((x - geometry.target_left).floor(), (y - geometry.target_top).round())),
  }
}

fn fire<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, target: NodeId, iface: &str, kind: &str, data: MouseData, trusted: bool) -> bool {
  let context = host::context_of(scope, realm);
  let scope = &mut v8::ContextScope::new(scope, context);
  let stamp = crate::impls::performance::now(realm);
  let mut event = EventData::new(kind, true, true, trusted, stamp);
  event.composed = true;
  event.mouse = Some(data);
  let (event_id, _) = crate::impls::events::create_event(scope, realm, iface, event);
  let target = host::node_obj(target);
  crate::impls::events::dispatch(scope, target, event_id)
}

pub fn synthetic_click<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, trusted: bool) {
  let Some(realm) = crate::impls::scripts::realm_of_node(node) else { return };
  let is_checkbox = dom(|dom| dom.node(node).is_html("input") && dom.attr(node, "type").map(|kind| kind.eq_ignore_ascii_case("checkbox")).unwrap_or(false));
  if is_checkbox {
    host::dom_mut(|dom| {
      let checked = dom.node(node).element().and_then(|element| element.checked).unwrap_or_else(|| dom.attr(node, "checked").is_some());
      if let Some(element) = dom.node_mut(node).element_mut() {
        element.checked = Some(!checked);
      }
    });
  }
  let data = MouseData { detail: if trusted { 1 } else { 0 }, pointer_id: -1, ..Default::default() };
  fire(scope, realm, node, "PointerEvent", "click", data, trusted);
  if is_checkbox {
    crate::impls::scripts::fire_element_event(scope, node, "input");
    crate::impls::scripts::fire_element_event(scope, node, "change");
  }
}

fn find_checkbox(doc: NodeId) -> Option<NodeId> {
  dom(|dom| {
    let body = dom.body(doc)?;
    let mut roots = vec![doc];
    if let Some(shadow) = dom.node(body).element().and_then(|element| element.shadow) {
      roots.insert(0, shadow);
    }
    for root in roots {
      let mut stack = vec![root];
      while let Some(current) = stack.pop() {
        for child in dom.children(current).into_iter().rev() {
          if dom.node(child).is_html("input") && dom.attr(child, "type").map(|kind| kind.eq_ignore_ascii_case("checkbox")).unwrap_or(false) {
            return Some(child);
          }
          stack.push(child);
          if let Some(shadow) = dom.node(child).element().and_then(|element| element.shadow) {
            stack.push(shadow);
          }
        }
      }
    }
    None
  })
}

fn closest_label(node: NodeId) -> NodeId {
  dom(|dom| {
    let mut current = Some(node);
    while let Some(id) = current {
      if dom.node(id).is_html("label") {
        return id;
      }
      current = dom.node(id).parent.filter(|parent| dom.node(*parent).is_element());
    }
    node
  })
}

fn cross_page<'s>(scope: &mut v8::PinScope<'s, '_>, page: RealmId) {
  let geometry = Geometry { client_x: 0.0, client_y: 0.0, screen_offset_x: 10.0, screen_offset_y: 153.0, target_left: 0.0, target_top: 0.0 };
  let doc = with(|host| host.realms[page as usize].doc);
  let stops: Vec<NodeId> = dom(|dom| {
    let html = dom.document_element(doc).unwrap_or(doc);
    let body = dom.body(doc).unwrap_or(html);
    let first = dom.element_children(body).first().copied().unwrap_or(body);
    let last = dom.element_children(body).last().copied().unwrap_or(body);
    vec![html, body, first, last]
  });
  let mut previous: Option<NodeId> = None;
  let steps = 11;
  for step in 0..steps {
    let target = stops[((step * stops.len()) / steps).min(stops.len() - 1)];
    let x = 900.0 - step as f64 * 52.0;
    let y = 640.0 - step as f64 * 27.0;
    if Some(target) != previous {
      if let Some(previous) = previous {
        fire(scope, page, previous, "PointerEvent", "pointerout", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
        fire(scope, page, previous, "MouseEvent", "mouseout", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
      }
      fire(scope, page, target, "PointerEvent", "pointerover", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
      fire(scope, page, target, "MouseEvent", "mouseover", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
      previous = Some(target);
    }
    fire(scope, page, target, "PointerEvent", "pointermove", mouse(&geometry, x, y, 0, 0, (-52.0, -27.0)), true);
    fire(scope, page, target, "MouseEvent", "mousemove", mouse(&geometry, x, y, 0, 0, (-52.0, -27.0)), true);
  }
}

fn latest_frame() -> Option<RealmId> {
  with(|host| host.realms.iter().enumerate().rev().find(|(_, realm)| realm.kind == host::RealmKind::Frame && !realm.closed).map(|(index, _)| index as RealmId))
}

/// Embedded mode (local patch): a widget frame with a visible checkbox exists.
pub fn widget_checkbox_ready() -> bool {
  latest_frame().map(|frame| {
    let doc = with(|host| host.realms[frame as usize].doc);
    find_checkbox(doc).is_some()
  }).unwrap_or(false)
}

/// Embedded mode (local patch): non-empty `cf-turnstile-response` value in
/// the page document (or any frame document: a widget in a player frame
/// hands its token to that frame), i.e. the widget completed.
pub fn turnstile_token(page: RealmId) -> Option<String> {
  let docs: Vec<NodeId> = with(|host| {
    let mut docs = vec![host.realms[page as usize].doc];
    docs.extend(host.realms.iter().filter(|realm| !realm.closed).map(|realm| realm.doc));
    docs
  });
  for doc in docs {
    let found = dom(|dom| {
      for id in dom.descendants(doc) {
        if dom.node(id).is_html("input") && dom.attr(id, "name").map(|name| name.eq_ignore_ascii_case("cf-turnstile-response")).unwrap_or(false) {
          if let Some(value) = dom.node(id).element().and_then(|element| element.value.clone()).filter(|value| !value.is_empty()).or_else(|| dom.attr(id, "value").map(str::to_string).filter(|value| !value.is_empty())) {
            return Some(value);
          }
        }
      }
      None
    });
    if found.is_some() {
      return found;
    }
  }
  None
}

pub fn click_checkbox<'s>(scope: &mut v8::PinScope<'s, '_>) -> bool {
  let frame = latest_frame();
  let Some(frame) = frame else { return false };
  let doc = with(|host| host.realms[frame as usize].doc);
  let Some(input) = find_checkbox(doc) else {
    host::log("checkbox not found");
    return false;
  };
  let checkbox = closest_label(input);
  let geometry = DEFAULT_GEOMETRY;
  let style = std::env::var("CF_CLICK").unwrap_or_default();
  let page = with(|host| host.realms[frame as usize].parent).unwrap_or(0);
  if !style.contains("no-travel") {
    cross_page(scope, page);
    let html = dom(|dom| dom.document_element(doc)).unwrap_or(doc);
    let steps = 12;
    for step in 0..steps {
      let progress = (step + 1) as f64 / steps as f64;
      let x = (geometry.client_x + (1.0 - progress) * 180.0).round();
      let y = (geometry.client_y + (1.0 - progress) * 20.0 * (progress * std::f64::consts::PI).sin()).round();
      let target = if step < steps - 3 { html } else { checkbox };
      fire(scope, frame, target, "PointerEvent", "pointermove", mouse(&geometry, x, y, 0, 0, (-15.0, 1.0)), true);
      fire(scope, frame, target, "MouseEvent", "mousemove", mouse(&geometry, x, y, 0, 0, (-15.0, 1.0)), true);
    }
  }
  let (x, y) = (geometry.client_x, geometry.client_y);
  fire(scope, frame, checkbox, "PointerEvent", "pointerover", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
  fire(scope, frame, checkbox, "MouseEvent", "mouseover", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
  fire(scope, frame, checkbox, "PointerEvent", "pointerdown", mouse(&geometry, x, y, 1, 0, (0.0, 0.0)), true);
  fire(scope, frame, checkbox, "MouseEvent", "mousedown", mouse(&geometry, x, y, 1, 1, (0.0, 0.0)), true);
  fire(scope, frame, checkbox, "PointerEvent", "pointerup", mouse(&geometry, x, y, 0, 0, (0.0, 0.0)), true);
  fire(scope, frame, checkbox, "MouseEvent", "mouseup", mouse(&geometry, x, y, 0, 1, (0.0, 0.0)), true);
  fire(scope, frame, input, "PointerEvent", "click", mouse(&geometry, x, y, 0, 1, (0.0, 0.0)), true);
  host::log("checkbox clicked");
  true
}
fn start_navigation(method: &str, url: String, body: Option<Vec<u8>>, referrer: Option<String>, label: &'static str) {
  with(|host| host.misc.insert("final-navigation", Box::new(Navigation { url: url.clone(), status: None, protocol: String::new(), body: Vec::new(), headers: Vec::new() })));
  let request = Request { method: method.into(), url, headers: Vec::new(), body, context: label, kind: "document", referrer };
  net::send_following(
    request,
    Box::new(move |_scope, response| {
      with(|host| {
        if let Some(navigation) = host.misc.get_mut("final-navigation").and_then(|value| value.downcast_mut::<Navigation>()) {
          match response {
            Ok(response) => {
              navigation.status = Some(response.status);
              navigation.protocol = response.protocol;
              navigation.url = response.url;
              navigation.headers = response.headers;
              navigation.body = response.body;
            }
            Err(_) => navigation.status = Some(0),
          }
        }
      });
    }),
  );
}

/// Follows a script-driven navigation of the challenge page itself, the way challenges that reload instead of submitting a form finish.
pub fn navigate_page(realm: RealmId, url: &str) {
  let page = with(|host| host.realms.get(realm as usize).map(|realm| realm.kind == host::RealmKind::Page).unwrap_or(false));
  if !page || with(|host| host.misc.contains_key("final-navigation")) {
    return;
  }
  let referrer = with(|host| host.realms[realm as usize].url.clone());
  let label = with(|host| host.realms[realm as usize].label);
  host::log(format!("following navigation {}", &url[..url.len().min(110)]));
  start_navigation("GET", url.to_string(), None, Some(referrer), label);
}

pub fn submit_form<'s>(scope: &mut v8::PinScope<'s, '_>, form: NodeId) {
  let _ = scope;
  let Some(realm) = crate::impls::scripts::realm_of_node(form) else { return };
  let (fields, method, action, doc_url) = dom(|dom| {
    let mut fields = Vec::new();
    for id in dom.descendants(form) {
      let Some(element) = dom.node(id).element() else { continue };
      if !matches!(element.local.as_str(), "input" | "textarea" | "select" | "button") {
        continue;
      }
      let Some(name) = dom.attr(id, "name").filter(|name| !name.is_empty()) else { continue };
      if dom.attr(id, "disabled").is_some() {
        continue;
      }
      let kind = dom.attr(id, "type").map(|kind| kind.to_ascii_lowercase()).unwrap_or_default();
      if matches!(kind.as_str(), "checkbox" | "radio") && !element.checked.unwrap_or_else(|| dom.attr(id, "checked").is_some()) {
        continue;
      }
      if matches!(kind.as_str(), "submit" | "button" | "reset" | "image") || element.local == "button" {
        continue;
      }
      let value = element.value.clone().unwrap_or_else(|| if element.local == "textarea" { dom.child_text(id) } else { dom.attr(id, "value").unwrap_or("").to_string() });
      fields.push((name.to_string(), value));
    }
    let method = dom.attr(form, "method").map(|method| method.to_ascii_uppercase()).filter(|method| method == "POST").unwrap_or_else(|| "GET".into());
    let doc_url = dom.doc_data(dom.node(form).doc).url.clone();
    let action = dom.attr(form, "action").filter(|action| !action.is_empty()).map(|action| crate::impls::location::resolve_url(&doc_url, action)).unwrap_or_else(|| doc_url.clone());
    (fields, method, action, doc_url)
  });
  let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields.iter()).finish();
  host::log(format!("form submitted {method} {}", &action[..action.len().min(110)]));
  let label = with(|host| host.realms[realm as usize].label);
  let url = if method == "GET" { format!("{}?{}", action.split('?').next().unwrap_or(&action), body) } else { action.clone() };
  start_navigation(&method, url, if method == "GET" { None } else { Some(body.into_bytes()) }, Some(doc_url), label);
}

pub fn navigation_done() -> Option<Navigated> {
  with(|host| {
    let navigation = host.misc.get("final-navigation")?.downcast_ref::<Navigation>()?;
    Some(Navigated { status: navigation.status?, protocol: navigation.protocol.clone(), url: navigation.url.clone(), headers: navigation.headers.clone(), body: navigation.body.clone() })
  })
}
