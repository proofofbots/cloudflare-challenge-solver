use crate::shape::{self, Info, Prop};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
  Get,
  Set,
  Method,
  StaticGet,
  StaticSet,
  StaticMethod,
  Construct,
}

#[allow(dead_code)]
#[derive(Debug)]
pub enum Throw {
  Type(String),
  Range(String),
  Syntax(String),
  Dom(&'static str, String),
  Pending,
}

pub type Res = Result<(), Throw>;
pub type Handler = for<'s, 'i> fn(&mut v8::PinScope<'s, 'i>, &v8::FunctionCallbackArguments<'s>, &mut v8::ReturnValue<'s, v8::Value>) -> Res;

pub struct Member {
  pub iface: usize,
  pub name: String,
  pub kind: Kind,
  pub length: i32,
  pub handler: Option<Handler>,
  pub ordered: bool,
  pub promise: bool,
}

fn promise_operations() -> &'static std::collections::HashSet<String> {
  static SET: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
  SET.get_or_init(|| serde_json::from_str::<Vec<String>>(include_str!("../data/promise-operations.json")).expect("promise-operations.json parses").into_iter().collect())
}

pub struct Iface {
  pub name: &'static str,
  pub key: String,
  pub shape: &'static shape::Interface,
  pub parent: Option<usize>,
}

pub struct Registry {
  pub ifaces: Vec<Iface>,
  pub by_name: HashMap<&'static str, usize>,
  pub worker_variants: HashMap<&'static str, usize>,
  pub members: Vec<Member>,
  templates: Vec<Option<v8::Global<v8::FunctionTemplate>>>,
  member_templates: HashMap<usize, v8::Global<v8::FunctionTemplate>>,
  pub missing: BTreeMap<usize, u32>,
}

thread_local! {
  pub static REGISTRY: RefCell<Registry> = RefCell::new(Registry::new());
}

const NAMED_CONSTRUCTORS: [(&str, &str); 3] = [("Option", "HTMLOptionElement"), ("Image", "HTMLImageElement"), ("Audio", "HTMLAudioElement")];

impl Registry {
  fn new() -> Self {
    let shape = shape::shape();
    let worker = shape::worker_shape();
    let mut entries: Vec<(String, &'static str, &'static shape::Interface, bool)> = Vec::new();
    for (name, iface) in &shape.interfaces {
      entries.push((name.clone(), name.as_str(), iface, false));
    }
    for (name, iface) in &worker.interfaces {
      match shape.interfaces.get(name) {
        None => entries.push((name.clone(), name.as_str(), iface, true)),
        Some(window_iface) => {
          if serde_json::to_string(&window_iface.proto.iter().map(|prop| (&prop.0, &prop.1)).collect::<Vec<_>>()).ok() != serde_json::to_string(&iface.proto.iter().map(|prop| (&prop.0, &prop.1)).collect::<Vec<_>>()).ok() {
            entries.push((format!("{name}@worker"), name.as_str(), iface, true));
          }
        }
      }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let by_key: HashMap<String, usize> = entries.iter().enumerate().map(|(index, entry)| (entry.0.clone(), index)).collect();
    let ifaces = entries
      .iter()
      .map(|(key, name, iface, in_worker)| {
        let parent_name = iface.proto_parent.as_deref().filter(|parent| *parent != "Object");
        let parent = parent_name.and_then(|parent| if *in_worker { by_key.get(&format!("{parent}@worker")).or_else(|| by_key.get(parent)).copied() } else { by_key.get(parent).copied() });
        let parent = if NAMED_CONSTRUCTORS.iter().any(|(named, _)| named == name) || parent_name == Some("Error") { None } else { parent };
        Iface { name, key: key.clone(), shape: iface, parent }
      })
      .collect::<Vec<_>>();
    let by_name: HashMap<&'static str, usize> = ifaces.iter().enumerate().filter(|(_, iface)| !iface.key.contains('@')).map(|(index, iface)| (iface.name, index)).collect();
    let worker_variants: HashMap<&'static str, usize> = ifaces.iter().enumerate().filter(|(_, iface)| iface.key.contains('@')).map(|(index, iface)| (iface.name, index)).collect();
    let count = ifaces.len();
    Registry { ifaces, by_name, worker_variants, members: Vec::new(), templates: (0..count).map(|_| None).collect(), member_templates: HashMap::new(), missing: BTreeMap::new() }
  }

  fn add_member(&mut self, iface: usize, name: &str, kind: Kind, length: i32) -> usize {
    let handler = crate::impls::lookup(self.ifaces[iface].name, name, kind);
    let ordered = matches!(kind, Kind::Method) && crate::dictionaries::find(self.ifaces[iface].name, name).next().is_some();
    let promise = matches!(kind, Kind::Method) && promise_operations().contains(&format!("{}.{name}", self.ifaces[iface].name));
    self.members.push(Member { iface, name: name.to_string(), kind, length, handler, ordered, promise });
    self.members.len() - 1
  }
}

pub fn iface_id(name: &str) -> Option<usize> {
  REGISTRY.with(|registry| registry.borrow().by_name.get(name).copied())
}

pub fn iface_id_in(name: &str, worker: bool) -> Option<usize> {
  REGISTRY.with(|registry| {
    let registry = registry.borrow();
    if worker {
      if let Some(id) = registry.worker_variants.get(name) {
        return Some(*id);
      }
    }
    registry.by_name.get(name).copied()
  })
}

pub fn iface_name(id: usize) -> &'static str {
  REGISTRY.with(|registry| registry.borrow().ifaces[id].name)
}

pub fn v8_str<'s>(scope: &v8::PinScope<'s, '_, ()>, text: &str) -> v8::Local<'s, v8::String> {
  v8::String::new(scope, text).unwrap()
}

pub fn key<'s>(scope: &v8::PinScope<'s, '_, ()>, name: &str) -> v8::Local<'s, v8::Name> {
  match name.strip_prefix("@@") {
    Some("iterator") => v8::Symbol::get_iterator(scope).into(),
    Some("asyncIterator") => v8::Symbol::get_async_iterator(scope).into(),
    Some("toStringTag") => v8::Symbol::get_to_string_tag(scope).into(),
    Some("unscopables") => v8::Symbol::get_unscopables(scope).into(),
    Some("toPrimitive") => v8::Symbol::get_to_primitive(scope).into(),
    Some("hasInstance") => v8::Symbol::get_has_instance(scope).into(),
    Some(other) => v8::Symbol::for_key(scope, v8_str(scope, other)).into(),
    None => v8_str(scope, name).into(),
  }
}

pub fn attributes(prop: &Prop) -> v8::PropertyAttribute {
  let mut attr = v8::PropertyAttribute::NONE;
  if !prop.enumerable() {
    attr = attr | v8::PropertyAttribute::DONT_ENUM;
  }
  if !prop.configurable() {
    attr = attr | v8::PropertyAttribute::DONT_DELETE;
  }
  if !prop.writable() {
    attr = attr | v8::PropertyAttribute::READ_ONLY;
  }
  attr
}

fn accessor_attributes(prop: &Prop) -> v8::PropertyAttribute {
  let mut attr = v8::PropertyAttribute::NONE;
  if !prop.enumerable() {
    attr = attr | v8::PropertyAttribute::DONT_ENUM;
  }
  if !prop.configurable() {
    attr = attr | v8::PropertyAttribute::DONT_DELETE;
  }
  attr
}

pub fn primitive<'s>(scope: &v8::PinScope<'s, '_, ()>, info: &Info) -> Option<v8::Local<'s, v8::Value>> {
  Some(match info {
    Info::Num { v } => match v {
      serde_json::Value::Number(number) => v8::Number::new(scope, number.as_f64().unwrap_or(0.0)).into(),
      serde_json::Value::String(text) => v8::Number::new(scope, text.parse::<f64>().unwrap_or(f64::NAN)).into(),
      _ => return None,
    },
    Info::Str { v } => v8_str(scope, v).into(),
    Info::Bool { v } => v8::Boolean::new(scope, *v).into(),
    Info::Undef => v8::undefined(scope).into(),
    Info::Null => v8::null(scope).into(),
    _ => return None,
  })
}

fn member_template<'s>(scope: &v8::PinScope<'s, '_, ()>, id: usize, signature: Option<v8::Local<'s, v8::Signature>>, class_name: &str) -> v8::Local<'s, v8::FunctionTemplate> {
  if let Some(existing) = REGISTRY.with(|registry| registry.borrow().member_templates.get(&id).map(|global| v8::Local::new(scope, global))) {
    return existing;
  }
  let (length, kind, promise) = REGISTRY.with(|registry| {
    let registry = registry.borrow();
    (registry.members[id].length, registry.members[id].kind, registry.members[id].promise)
  });
  let signature = if promise { None } else { signature };
  let data = v8::Integer::new(scope, id as i32);
  let side_effect = if matches!(kind, Kind::Get | Kind::StaticGet) { v8::SideEffectType::HasNoSideEffect } else { v8::SideEffectType::HasSideEffect };
  let mut builder = v8::FunctionTemplate::builder(member_trampoline).data(data.into()).length(length).constructor_behavior(v8::ConstructorBehavior::Throw).side_effect_type(side_effect);
  if let Some(signature) = signature.filter(|_| std::env::var("CF_NO_SIGNATURE").is_err()) {
    builder = builder.signature(signature);
  }
  let template = builder.build(scope);
  template.set_class_name(v8_str(scope, class_name));
  let global = v8::Global::new(scope, template);
  REGISTRY.with(|registry| registry.borrow_mut().member_templates.insert(id, global));
  template
}

fn install_props<'s>(scope: &v8::PinScope<'s, '_, ()>, target: &v8::Local<'s, v8::Template>, accessors: &dyn Fn(v8::Local<'s, v8::Name>, Option<v8::Local<'s, v8::FunctionTemplate>>, Option<v8::Local<'s, v8::FunctionTemplate>>, v8::PropertyAttribute), props: &[Prop], iface: usize, statics: bool, signature: Option<v8::Local<'s, v8::Signature>>, value_iterable: bool) {
  let (get_kind, set_kind, method_kind) = if statics { (Kind::StaticGet, Kind::StaticSet, Kind::StaticMethod) } else { (Kind::Get, Kind::Set, Kind::Method) };
  let mut by_function_name: HashMap<String, v8::Local<'s, v8::FunctionTemplate>> = HashMap::new();
  for prop in props {
    let name = prop.name();
    if matches!(name, "constructor" | "prototype" | "length" | "name") && (statics || name == "constructor") {
      continue;
    }
    let property_key = key(scope, name);
    match &prop.2 {
      Info::Accessor { g, s } => {
        let getter = g.as_ref().map(|_| {
          let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(iface, name, get_kind, 0));
          member_template(scope, id, signature, &format!("get {name}"))
        });
        let setter = s.as_ref().map(|_| {
          let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(iface, name, set_kind, 1));
          member_template(scope, id, signature, &format!("set {name}"))
        });
        if getter.is_some() || setter.is_some() {
          accessors(property_key, getter, setter, accessor_attributes(prop));
        }
      }
      Info::Func(function) => {
        if value_iterable && !statics {
          let intrinsic = match (name, function.n.as_str()) {
            ("@@iterator", _) | ("values", "values") => Some(v8::Intrinsic::ArrayProtoValues),
            ("entries", "entries") => Some(v8::Intrinsic::ArrayProtoEntries),
            ("keys", "keys") => Some(v8::Intrinsic::ArrayProtoKeys),
            ("forEach", "forEach") => Some(v8::Intrinsic::ArrayProtoForEach),
            _ => None,
          };
          if let Some(intrinsic) = intrinsic {
            target.set_intrinsic_data_property(property_key, intrinsic, attributes(prop));
            continue;
          }
        }
        if name.starts_with("@@") {
          if let Some(existing) = by_function_name.get(&function.n) {
            target.set_with_attr(property_key, (*existing).into(), attributes(prop));
            continue;
          }
        }
        let member_name = if name.starts_with("@@") { function.n.as_str() } else { name };
        let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(iface, member_name, method_kind, function.l));
        let template = member_template(scope, id, if statics { None } else { signature }, &function.n);
        by_function_name.insert(function.n.clone(), template);
        target.set_with_attr(property_key, template.into(), attributes(prop));
      }
      Info::Obj { .. } => {}
      other => {
        if let Some(value) = primitive(scope, other) {
          target.set_with_attr(property_key, value.into(), attributes(prop));
        }
      }
    }
  }
}

fn instance_label(iface: &str) -> Option<&'static str> {
  match iface {
    "Location" => Some("location"),
    "Document" => Some("document"),
    "Event" => Some("event"),
    _ => None,
  }
}

pub fn template<'s>(scope: &v8::PinScope<'s, '_, ()>, iface: usize) -> v8::Local<'s, v8::FunctionTemplate> {
  if let Some(existing) = REGISTRY.with(|registry| registry.borrow().templates[iface].as_ref().map(|global| v8::Local::new(scope, global))) {
    return existing;
  }
  let (name, shape, parent) = REGISTRY.with(|registry| {
    let registry = registry.borrow();
    let entry = &registry.ifaces[iface];
    (entry.name, entry.shape, entry.parent)
  });
  let parent_template = parent.map(|parent| template(scope, parent));
  let data = v8::Integer::new(scope, iface as i32);
  let constructor = v8::FunctionTemplate::builder(construct_trampoline).data(data.into()).length(shape.l).build(scope);
  constructor.set_class_name(v8_str(scope, name));
  if !NAMED_CONSTRUCTORS.iter().any(|(named, _)| *named == name) {
    constructor.read_only_prototype();
  }
  if let Some(parent_template) = parent_template {
    constructor.inherit(parent_template);
  }
  let instance = constructor.instance_template(scope);
  instance.set_internal_field_count(1);
  let signature = v8::Signature::new(scope, constructor);
  let prototype = constructor.prototype_template(scope);
  let value_iterable = shape.proto.iter().any(|prop| prop.name() == "@@iterator" && matches!(&prop.2, Info::Func(function) if function.n == "values")) && shape.proto.iter().any(|prop| prop.name() == "length");
  {
    let target: v8::Local<v8::Template> = prototype.into();
    let accessors = |key: v8::Local<'s, v8::Name>, getter, setter, attr| prototype.set_accessor_property(key, getter, setter, attr);
    let prototype_signature = if name == "EventTarget" { None } else { Some(signature) };
    install_props(scope, &target, &accessors, &shape.proto, iface, false, prototype_signature, value_iterable);
  }
  {
    let target: v8::Local<v8::Template> = constructor.into();
    let accessors = |key: v8::Local<'s, v8::Name>, getter, setter, attr| constructor.set_accessor_property(key, getter, setter, attr);
    install_props(scope, &target, &accessors, &shape.statics, iface, true, None, false);
  }
  let mut ancestor = Some(iface);
  while let Some(current) = ancestor {
    let (current_name, next) = REGISTRY.with(|registry| {
      let registry = registry.borrow();
      (registry.ifaces[current].name, registry.ifaces[current].parent)
    });
    if let Some(label) = instance_label(current_name) {
      if let Some(own) = shape::shape().instances.get(label) {
        let target: v8::Local<v8::Template> = instance.into();
        let accessors = |key: v8::Local<'s, v8::Name>, getter, setter, attr| instance.set_accessor_property(key, getter, setter, attr);
        install_props(scope, &target, &accessors, &own.props, current, false, Some(signature), false);
      }
    }
    ancestor = next;
  }
  if name == "Window" {
    instance.set_immutable_proto();
  }
  if has_indexed_getter(iface) {
    instance.set_indexed_property_handler(v8::IndexedPropertyHandlerConfiguration::new().getter(crate::impls::collections::indexed_getter).query(crate::impls::collections::indexed_query).enumerator(crate::impls::collections::indexed_enumerator));
  }
  if name == "CSSStyleDeclaration" {
    instance.set_named_property_handler(v8::NamedPropertyHandlerConfiguration::new().getter(crate::impls::css::style_named_get).setter(crate::impls::css::style_named_set).query(crate::impls::css::style_named_query).enumerator(crate::impls::css::style_named_enumerator));
  }
  if name == "DOMStringMap" {
    use crate::impls::dataset;
    instance.set_named_property_handler(v8::NamedPropertyHandlerConfiguration::new().getter(dataset::named_get).setter(dataset::named_set).query(dataset::named_query).deleter(dataset::named_delete).enumerator(dataset::named_enumerator));
  }
  if name == "Storage" {
    instance.set_named_property_handler(v8::NamedPropertyHandlerConfiguration::new().getter(crate::impls::misc::storage_named_get).setter(crate::impls::misc::storage_named_set).flags(v8::PropertyHandlerFlags::NON_MASKING));
  }
  let global = v8::Global::new(scope, constructor);
  REGISTRY.with(|registry| registry.borrow_mut().templates[iface] = Some(global));
  constructor
}

fn has_indexed_getter(iface: usize) -> bool {
  let mut current = Some(iface);
  while let Some(id) = current {
    let (shape, parent, name) = REGISTRY.with(|registry| {
      let registry = registry.borrow();
      (registry.ifaces[id].shape, registry.ifaces[id].parent, registry.ifaces[id].name)
    });
    if name == "HTMLFormElement" || shape.proto.iter().any(|prop| prop.name() == "item") {
      return name != "HTMLFormElement" || true;
    }
    current = parent;
  }
  false
}

pub fn throw(scope: &mut v8::PinScope, error: Throw) {
  let exception = match error {
    Throw::Pending => return,
    Throw::Type(message) => v8::Exception::type_error(scope, v8_str(scope, &message)),
    Throw::Range(message) => v8::Exception::range_error(scope, v8_str(scope, &message)),
    Throw::Syntax(message) => v8::Exception::syntax_error(scope, v8_str(scope, &message)),
    Throw::Dom(name, message) => crate::impls::dom_exception(scope, name, &message),
  };
  scope.throw_exception(exception);
}

thread_local! {
  static TRACE: bool = std::env::var("CF_TRACE").is_ok();
}

fn recorded_values() -> &'static HashMap<(String, String), Info> {
  crate::machine::memo(crate::machine::Slot::BindingValues, || {
    let mut map = HashMap::new();
    for shape in [shape::worker_shape(), shape::shape()] {
      for instance in shape.instances.values() {
        let own = instance.chain.first().cloned().flatten().unwrap_or_default();
        for value in &instance.values {
          let owner = if value.0 == "(own)" { own.clone() } else { value.0.clone() };
          if matches!(value.2, Info::Accessor { .. }) {
            continue;
          }
          map.insert((owner.clone(), value.1.clone()), value.2.clone());
          if value.0 == "(own)" {
            for label_owner in ["Window", "Location", "Document", "Event", "DedicatedWorkerGlobalScope"] {
              map.entry((label_owner.to_string(), value.1.clone())).or_insert_with(|| value.2.clone());
            }
          }
        }
      }
    }
    map
  })
}

fn recorded_default<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: &v8::FunctionCallbackArguments<'s>, id: usize, rv: &mut v8::ReturnValue<'s, v8::Value>) -> bool {
  let (iface, member) = REGISTRY.with(|registry| {
    let registry = registry.borrow();
    let member = &registry.members[id];
    if !matches!(member.kind, Kind::Get | Kind::StaticGet) {
      return (String::new(), String::new());
    }
    (registry.ifaces[member.iface].name.to_string(), member.name.clone())
  });
  if member.is_empty() {
    return false;
  }
  let Some(info) = recorded_values().get(&(iface.clone(), member.clone())) else { return false };
  if std::env::var("CF_MISSING").is_ok() {
    let shown: String = format!("{info:?}").chars().take(80).collect();
    crate::host::log(format!("recorded default {iface}.{member} {shown}"));
  }
  match info {
    Info::Obj { c, .. } => {
      let class = c.trim_start_matches("[object ").trim_end_matches(']').to_string();
      let builtin: Option<v8::Local<v8::Value>> = match class.as_str() {
        "Object" => Some(v8::Object::new(scope).into()),
        "Array" => Some(v8::Array::new(scope, 0).into()),
        "Error" => {
          let message = v8_str(scope, "");
          Some(v8::Exception::error(scope, message))
        }
        "Promise" => {
          let resolver = v8::PromiseResolver::new(scope).unwrap();
          let undefined = v8::undefined(scope).into();
          resolver.resolve(scope, undefined);
          Some(resolver.get_promise(scope).into())
        }
        _ => None,
      };
      if let Some(value) = builtin {
        rv.set(value);
        return true;
      }
      let realm = crate::impls::window::realm_for_receiver(scope, args);
      let key: &'static str = Box::leak(format!("default:{iface}.{member}").into_boxed_str());
      let object = crate::impls::window::singleton(scope, realm, key, &class, || crate::host::Backing::Plain);
      rv.set(object.into());
      true
    }
    other => match primitive(scope, other) {
      Some(value) => {
        rv.set(value);
        true
      }
      None => false,
    },
  }
}

fn member_trampoline<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue<'s, v8::Value>) {
  let id = v8::Local::<v8::Integer>::try_from(args.data()).map(|data| data.value() as usize).unwrap_or(0);
  if TRACE.with(|trace| *trace) {
    let label = REGISTRY.with(|registry| {
      let registry = registry.borrow();
      let member = &registry.members[id];
      format!("{}.{} {:?}", registry.ifaces[member.iface].name, member.name, member.kind)
    });
    eprintln!("call {label}");
  }
  let profile_start = PROFILE.with(|profile| profile.borrow().as_ref().map(|_| std::time::Instant::now()));
  member_dispatch(scope, &args, id, &mut rv);
  if let Some(start) = profile_start {
    let spent = start.elapsed();
    PROFILE.with(|profile| {
      if let Some(table) = profile.borrow_mut().as_mut() {
        let entry = table.entry(id).or_insert((0, std::time::Duration::ZERO));
        entry.0 += 1;
        entry.1 += spent;
      }
    });
  }
}

thread_local! {
  static PROFILE: RefCell<Option<HashMap<usize, (u64, std::time::Duration)>>> = RefCell::new(std::env::var("CF_PROFILE").ok().map(|_| HashMap::new()));
}

fn describe_arguments(scope: &mut v8::PinScope, args: &v8::FunctionCallbackArguments) -> String {
  let mut parts = Vec::new();
  for index in 0..args.length() {
    let value = args.get(index);
    let text = value.to_rust_string_lossy(scope);
    parts.push(format!("{}:{}", value.type_repr(), text.chars().take(80).collect::<String>()));
  }
  format!("[{}]", parts.join(", "))
}

pub fn missing_report() {
  if std::env::var("CF_MISSING").is_err() {
    return;
  }
  REGISTRY.with(|registry| {
    let registry = registry.borrow();
    for (id, count) in &registry.missing {
      let member = &registry.members[*id];
      eprintln!("missing {}.{} {:?} {count} calls", registry.ifaces[member.iface].name, member.name, member.kind);
    }
  });
}

pub fn profile_report() {
  let Some(table) = PROFILE.with(|profile| profile.borrow().clone()) else { return };
  let mut rows: Vec<_> = table.into_iter().collect();
  rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
  let total: std::time::Duration = rows.iter().map(|row| row.1 .1).sum();
  eprintln!("profile: {} members, {:.1} ms inclusive", rows.len(), total.as_secs_f64() * 1000.0);
  REGISTRY.with(|registry| {
    let registry = registry.borrow();
    for (id, (count, spent)) in rows.iter().take(40) {
      let member = &registry.members[*id];
      eprintln!("{:9.2} ms {:7} calls {}.{} {:?}", spent.as_secs_f64() * 1000.0, count, registry.ifaces[member.iface].name, member.name, member.kind);
    }
  });
}

thread_local! {
  static LOG_PROXY_ARGUMENTS: bool = std::env::var("CF_PROXY_ARGS").is_ok();
}

fn log_proxy_arguments(args: &v8::FunctionCallbackArguments, name: impl FnOnce() -> String) {
  if !LOG_PROXY_ARGUMENTS.with(|enabled| *enabled) {
    return;
  }
  let proxied: Vec<String> = (0..args.length()).filter(|index| args.get(*index).is_proxy()).map(|index| index.to_string()).collect();
  if !proxied.is_empty() {
    crate::host::log(format!("proxy argument {} at {}", name(), proxied.join(",")));
  }
}

fn rejected<'s>(scope: &mut v8::PinScope<'s, '_>, error: Throw) -> Option<v8::Local<'s, v8::Value>> {
  let exception = match error {
    Throw::Pending => return None,
    Throw::Type(message) => v8::Exception::type_error(scope, v8_str(scope, &message)),
    Throw::Range(message) => v8::Exception::range_error(scope, v8_str(scope, &message)),
    Throw::Syntax(message) => v8::Exception::syntax_error(scope, v8_str(scope, &message)),
    Throw::Dom(name, message) => crate::impls::dom_exception(scope, name, &message),
  };
  let resolver = v8::PromiseResolver::new(scope)?;
  resolver.reject(scope, exception);
  Some(resolver.get_promise(scope).into())
}

fn receiver_matches<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, id: usize) -> bool {
  let iface = REGISTRY.with(|registry| registry.borrow().members[id].iface);
  let this: v8::Local<v8::Value> = args.this().into();
  if crate::host::obj_id(scope, args.this()).is_none() {
    return false;
  }
  let Some(constructor) = interface_object(scope, iface) else { return true };
  this.instance_of(scope, constructor.into()).unwrap_or(false)
}

fn promise_dispatch<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: &v8::FunctionCallbackArguments<'s>, id: usize, handler: Option<Handler>, rv: &mut v8::ReturnValue<'s, v8::Value>) {
  if !receiver_matches(scope, args, id) {
    let label = REGISTRY.with(|registry| {
      let registry = registry.borrow();
      let member = &registry.members[id];
      format!("Failed to execute '{}' on '{}': Illegal invocation", member.name, registry.ifaces[member.iface].name)
    });
    if let Some(promise) = rejected(scope, Throw::Type(label)) {
      rv.set(promise);
    }
    return;
  }
  let Some(handler) = handler else {
    let resolver = v8::PromiseResolver::new(scope).unwrap();
    let undefined = v8::undefined(scope).into();
    resolver.resolve(scope, undefined);
    rv.set(resolver.get_promise(scope).into());
    return;
  };
  if let Err(error) = handler(scope, args, rv) {
    match rejected(scope, error) {
      Some(promise) => rv.set(promise),
      None => {}
    }
  }
}

struct Restore(usize);

impl Drop for Restore {
  fn drop(&mut self) {
    crate::dictionaries::truncate(self.0);
  }
}

fn member_dispatch<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: &v8::FunctionCallbackArguments<'s>, id: usize, rv: &mut v8::ReturnValue<'s, v8::Value>) {
  let handler = REGISTRY.with(|registry| registry.borrow().members[id].handler);
  log_proxy_arguments(args, || {
    REGISTRY.with(|registry| {
      let registry = registry.borrow();
      let member = &registry.members[id];
      format!("{}.{}", registry.ifaces[member.iface].name, member.name)
    })
  });
  if std::env::var("CF_NO_SIGNATURE").is_ok() {
    let this = args.this();
    if crate::host::obj_id(scope, this).is_none() {
      let member = REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let member = &registry.members[id];
        format!("{}.{} {:?}", registry.ifaces[member.iface].name, member.name, member.kind)
      });
      crate::host::log(format!("receiver without wrapper on {member}"));
    }
  }
  let ordered = REGISTRY.with(|registry| {
    let registry = registry.borrow();
    let member = &registry.members[id];
    member.ordered.then(|| (registry.ifaces[member.iface].name, member.name.clone()))
  });
  let depth = match ordered.map(|(iface_name, member_name)| crate::dictionaries::convert(scope, args, iface_name, &member_name)).unwrap_or(crate::dictionaries::Converted::Ready(crate::dictionaries::depth())) {
    crate::dictionaries::Converted::Ready(depth) => depth,
    crate::dictionaries::Converted::Missing(message) => {
      throw(scope, Throw::Type(message));
      return;
    }
    crate::dictionaries::Converted::Threw => return,
    crate::dictionaries::Converted::Rejected(promise) => {
      rv.set(promise);
      return;
    }
  };
  let _restore = Restore(depth);
  if REGISTRY.with(|registry| registry.borrow().members[id].promise) {
    promise_dispatch(scope, args, id, handler, rv);
    return;
  }
  match handler {
    Some(handler) => {
      if let Err(error) = handler(scope, args, rv) {
        if let Throw::Type(message) = &error {
          let member = REGISTRY.with(|registry| {
            let registry = registry.borrow();
            let member = &registry.members[id];
            format!("{}.{}", registry.ifaces[member.iface].name, member.name)
          });
          crate::host::log(format!("binding refused {member}: {message}"));
        }
        throw(scope, error);
      }
    }
    None => {
      if recorded_default(scope, args, id, rv) {
        return;
      }
      REGISTRY.with(|registry| *registry.borrow_mut().missing.entry(id).or_insert(0) += 1);
      if std::env::var("CF_MISSING").is_ok() {
        let name = REGISTRY.with(|registry| {
          let registry = registry.borrow();
          let member = &registry.members[id];
          format!("{}.{}", registry.ifaces[member.iface].name, member.name)
        });
        let receiver: v8::Local<v8::Value> = args.this().into();
        let receiver: String = receiver.to_rust_string_lossy(scope).chars().take(60).collect();
        crate::host::log(format!("missing call {name} on {receiver} with {}", describe_arguments(scope, args)));
      }
      rv.set_undefined();
    }
  }
}

fn construct_trampoline<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue<'s, v8::Value>) {
  let iface = v8::Local::<v8::Integer>::try_from(args.data()).map(|data| data.value() as usize).unwrap_or(0);
  let name = iface_name(iface);
  log_proxy_arguments(&args, || format!("new {name}"));
  if !args.is_construct_call() {
    let message = recorded_refusal(iface, false).unwrap_or_else(|| format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."));
    throw(scope, Throw::Type(message));
    return;
  }
  let depth = match crate::dictionaries::convert(scope, &args, name, "constructor") {
    crate::dictionaries::Converted::Ready(depth) => depth,
    crate::dictionaries::Converted::Missing(message) => {
      throw(scope, Throw::Type(message));
      return;
    }
    crate::dictionaries::Converted::Threw | crate::dictionaries::Converted::Rejected(_) => return,
  };
  let _restore = Restore(depth);
  match crate::impls::lookup(name, "constructor", Kind::Construct) {
    Some(handler) => {
      if let Err(error) = handler(scope, &args, &mut rv) {
        throw(scope, error);
      }
    }
    None if crate::impls::custom_elements::construct(scope, &args, &mut rv, name) => {}
    None => {
      let detail = if std::env::var("CF_MISSING").is_ok() { format!(" with {}", describe_arguments(scope, &args)) } else { String::new() };
      crate::host::log(format!("illegal constructor {name}{detail}"));
      throw(scope, Throw::Type(recorded_refusal(iface, true).unwrap_or_else(|| "Illegal constructor".to_string())))
    }
  }
}

fn lazy_interface(scope: &mut v8::PinScope, _key: v8::Local<v8::Name>, args: v8::PropertyCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
  let iface = v8::Local::<v8::Integer>::try_from(args.data()).map(|data| data.value() as usize).unwrap_or(0);
  let holder = args.holder();
  match holder.get_creation_context(scope) {
    Some(context) => {
      let scope = &mut v8::ContextScope::new(scope, context);
      if let Some(function) = interface_object(scope, iface) {
        rv.set(function.into());
      }
    }
    None => {
      if let Some(function) = interface_object(scope, iface) {
        rv.set(function.into());
      }
    }
  }
}

struct WorkerContext;

struct UsedInterfaces(RefCell<HashSet<usize>>);

fn first_use_in_context<'s>(scope: &mut v8::PinScope<'s, '_>, iface: usize) -> bool {
  let context = scope.get_current_context();
  let used = context.get_slot::<UsedInterfaces>().unwrap_or_else(|| {
    let used = Rc::new(UsedInterfaces(RefCell::new(HashSet::new())));
    context.set_slot(used.clone());
    used
  });
  let first = used.0.borrow_mut().insert(iface);
  first
}

fn finish_prototype<'s>(scope: &mut v8::PinScope<'s, '_>, iface: usize, function: v8::Local<'s, v8::Function>) {
  let shape = REGISTRY.with(|registry| registry.borrow().ifaces[iface].shape);
  let prototype_key = v8_str(scope, "prototype");
  let Some(prototype) = function.get(scope, prototype_key.into()).and_then(|value| value.to_object(scope)) else { return };
  let names = ["value", "get", "set"].map(|name| v8_str(scope, name));
  for prop in shape.proto.iter().skip_while(|prop| prop.name() != "constructor").skip(1) {
    let property_key = key(scope, prop.name());
    if let Info::Obj { k, .. } = &prop.2 {
      let null = v8::null(scope).into();
      let object = v8::Object::with_prototype_and_properties(scope, null, &[], &[]);
      let yes = v8::Boolean::new(scope, true);
      for name in k {
        let name = v8_str(scope, name);
        object.set(scope, name.into(), yes.into());
      }
      prototype.define_property(scope, property_key, &data_descriptor(object.into(), prop));
      continue;
    }
    if prop.name().starts_with("@@") {
      continue;
    }
    let Some(existing) = prototype.get_own_property_descriptor(scope, property_key).and_then(|value| value.to_object(scope)) else { continue };
    let [value, get, set] = names.map(|name| existing.get(scope, name.into()).unwrap_or_else(|| v8::undefined(scope).into()));
    let mut descriptor = if matches!(prop.2, Info::Accessor { .. }) { v8::PropertyDescriptor::new_from_get_set(get, set) } else { v8::PropertyDescriptor::new_from_value_writable(value, prop.writable()) };
    descriptor.set_enumerable(prop.enumerable());
    descriptor.set_configurable(prop.configurable());
    prototype.delete(scope, property_key.into());
    prototype.define_property(scope, property_key, &descriptor);
  }
}

fn recorded_refusal(iface: usize, construct: bool) -> Option<String> {
  let shape = REGISTRY.with(|registry| registry.borrow().ifaces[iface].shape);
  let text = if construct { shape.construct.as_ref() } else { shape.call.as_ref() };
  text.and_then(|text| text.strip_prefix("TypeError: ")).map(str::to_string)
}

pub fn interface_object<'s>(scope: &mut v8::PinScope<'s, '_>, iface: usize) -> Option<v8::Local<'s, v8::Function>> {
  let template = template(scope, iface);
  let function = template.get_function(scope)?;
  if !first_use_in_context(scope, iface) {
    return Some(function);
  }
  let name = iface_name(iface);
  let parent = if name == "Window" { iface_id("EventTarget") } else { REGISTRY.with(|registry| registry.borrow().ifaces[iface].parent) };
  if let Some(parent) = parent {
    let parent = interface_object(scope, parent)?;
    function.set_prototype(scope, parent.into());
  }
  finish_prototype(scope, iface, function);
  let in_worker = scope.get_current_context().get_slot::<WorkerContext>().is_some();
  if let Some(exposed) = shape::worker_shape().interfaces.get(name).filter(|_| in_worker) {
    let base = REGISTRY.with(|registry| registry.borrow().ifaces[iface].shape);
    for prop in base.statics.iter().filter(|prop| !exposed.statics.iter().any(|kept| kept.0 == prop.0)) {
      let property_key = key(scope, prop.name());
      function.delete(scope, property_key.into());
    }
  }
  let error_child = REGISTRY.with(|registry| registry.borrow().ifaces[iface].shape.proto_parent.as_deref() == Some("Error"));
  if error_child {
    let global = scope.get_current_context().global(scope);
    let error_key = v8_str(scope, "Error");
    let prototype_key = v8_str(scope, "prototype");
    if let Some(error) = global.get(scope, error_key.into()).and_then(|value| value.to_object(scope)) {
      if let (Some(error_prototype), Some(own_prototype)) = (error.get(scope, prototype_key.into()), function.get(scope, prototype_key.into()).and_then(|value| value.to_object(scope))) {
        own_prototype.set_prototype(scope, error_prototype);
      }
    }
  }
  if let Some((_, target)) = NAMED_CONSTRUCTORS.iter().find(|(named, _)| *named == name) {
    let target_id = iface_id(target)?;
    let target_function = interface_object(scope, target_id)?;
    let prototype_key = v8_str(scope, "prototype");
    let prototype = target_function.get(scope, prototype_key.into())?;
    let descriptor = v8::PropertyDescriptor::new_from_value_writable(prototype, false);
    function.define_property(scope, prototype_key.into(), &descriptor);
  }
  Some(function)
}

pub fn install_window_globals<'s>(scope: &mut v8::PinScope<'s, '_>, global: v8::Local<'s, v8::Object>) {
  install_globals(scope, global, false);
}

pub fn install_globals<'s>(scope: &mut v8::PinScope<'s, '_>, global: v8::Local<'s, v8::Object>, worker: bool) {
  let shape = if worker { shape::worker_shape() } else { shape::shape() };
  if worker {
    scope.get_current_context().set_slot(Rc::new(WorkerContext));
    let shared = v8_str(scope, "SharedArrayBuffer");
    global.delete(scope, shared.into());
  }
  order_data_view(scope, global);
  let window = iface_id(if worker { "DedicatedWorkerGlobalScope" } else { "Window" }).expect("global interface");
  let mut reorder = false;
  for prop in &shape.global {
    let name = prop.name();
    let property_key = key(scope, name);
    if global.has_own_property(scope, property_key).unwrap_or(false) {
      if name == "undefined" {
        reorder = true;
        continue;
      }
      if reorder {
        if let Some(value) = global.get(scope, property_key.into()) {
          global.delete(scope, property_key.into());
          global.define_property(scope, property_key, &data_descriptor(value, prop));
        }
      }
      continue;
    }
    match &prop.2 {
      Info::Func(function) => {
        if let Some(iface) = iface_id_in(&function.n, worker).filter(|_| function.n == name || NAMED_CONSTRUCTORS.iter().any(|(named, _)| *named == name) || shape.interfaces.contains_key(&function.n)) {
          let data = v8::Integer::new(scope, iface as i32);
          global.set_lazy_data_property_with_data(scope, property_key, lazy_interface, data.into(), v8::PropertyAttribute::DONT_ENUM, v8::SideEffectType::HasNoSideEffect, v8::SideEffectType::HasSideEffect);
          continue;
        }
        let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(window, name, Kind::Method, function.l));
        let template = member_template(scope, id, None, &function.n);
        if let Some(value) = template.get_function(scope) {
          let descriptor = data_descriptor(value.into(), prop);
          global.define_property(scope, property_key, &descriptor);
        }
      }
      Info::Accessor { g, s } => {
        let getter = g.as_ref().and_then(|_| {
          let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(window, name, Kind::Get, 0));
          member_template(scope, id, None, &format!("get {name}")).get_function(scope)
        });
        let setter = s.as_ref().and_then(|_| {
          let id = REGISTRY.with(|registry| registry.borrow_mut().add_member(window, name, Kind::Set, 1));
          member_template(scope, id, None, &format!("set {name}")).get_function(scope)
        });
        let undefined = v8::undefined(scope).into();
        let mut descriptor = v8::PropertyDescriptor::new_from_get_set(getter.map(Into::into).unwrap_or(undefined), setter.map(Into::into).unwrap_or(undefined));
        descriptor.set_enumerable(prop.enumerable());
        descriptor.set_configurable(prop.configurable());
        global.define_property(scope, property_key, &descriptor);
      }
      Info::Obj { .. } if name == "chrome" => {
        let object = chrome_object(scope);
        let descriptor = data_descriptor(object.into(), prop);
        global.define_property(scope, property_key, &descriptor);
      }
      Info::Obj { .. } => {
        if let Some(namespace) = shape.namespaces.get(name) {
          let object = namespace_object(scope, name, namespace);
          let descriptor = data_descriptor(object.into(), prop);
          global.define_property(scope, property_key, &descriptor);
        }
      }
      other => {
        if let Some(value) = primitive(scope, other) {
          let descriptor = data_descriptor(value, prop);
          global.define_property(scope, property_key, &descriptor);
        }
      }
    }
  }
}

fn order_data_view<'s>(scope: &mut v8::PinScope<'s, '_>, global: v8::Local<'s, v8::Object>) {
  let read = |scope: &mut v8::PinScope<'s, '_>, object: v8::Local<'s, v8::Object>, name: &str| {
    let key = v8_str(scope, name);
    object.get(scope, key.into()).and_then(|value| value.to_object(scope))
  };
  let Some(prototype) = read(scope, global, "DataView").and_then(|view| read(scope, view, "prototype")) else { return };
  for name in ["getFloat32", "setFloat32", "getFloat64", "setFloat64", "getBigInt64", "setBigInt64", "getBigUint64", "setBigUint64"] {
    let Some(method) = read(scope, prototype, name) else { continue };
    let key = v8_str(scope, name);
    prototype.delete(scope, key.into());
    prototype.define_own_property(scope, key.into(), method.into(), v8::PropertyAttribute::DONT_ENUM);
  }
}

fn chrome_object<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Object> {
  let object = v8::Object::new(scope);
  for name in ["loadTimes", "csi"] {
    let template = v8::FunctionTemplate::builder(chrome_noop).length(0).constructor_behavior(v8::ConstructorBehavior::Throw).build(scope);
    if let Some(function) = template.get_function(scope) {
      let key = v8_str(scope, name);
      object.set(scope, key.into(), function.into());
    }
  }
  let android = crate::machine::profile().and_then(|profile| profile["userAgent"].as_str()).is_some_and(|user_agent| user_agent.contains("Android"));
  if !android {
    let app = v8::Object::new(scope);
    let installed_key = v8_str(scope, "isInstalled");
    let installed = v8::Boolean::new(scope, false);
    app.set(scope, installed_key.into(), installed.into());
    for name in ["getDetails", "getIsInstalled", "installState", "runningState"] {
      let template = v8::FunctionTemplate::builder(chrome_noop).length(0).constructor_behavior(v8::ConstructorBehavior::Throw).build(scope);
      template.set_class_name(v8_str(scope, name));
      if let Some(function) = template.get_function(scope) {
        let key = v8_str(scope, name);
        app.set(scope, key.into(), function.into());
      }
    }
    for (group, values) in [("InstallState", [("DISABLED", "disabled"), ("INSTALLED", "installed"), ("NOT_INSTALLED", "not_installed")].as_slice()), ("RunningState", [("CANNOT_RUN", "cannot_run"), ("READY_TO_RUN", "ready_to_run"), ("RUNNING", "running")].as_slice())] {
      let inner = v8::Object::new(scope);
      for (key, value) in values {
        let key = v8_str(scope, key);
        let value = v8_str(scope, value);
        inner.set(scope, key.into(), value.into());
      }
      let group_key = v8_str(scope, group);
      app.set(scope, group_key.into(), inner.into());
    }
    let app_key = v8_str(scope, "app");
    object.set(scope, app_key.into(), app.into());
  }
  object
}

fn chrome_noop<'s, 'i>(_scope: &mut v8::PinScope<'s, 'i>, _args: v8::FunctionCallbackArguments<'s>, _rv: v8::ReturnValue<'s, v8::Value>) {}

fn data_descriptor<'s>(value: v8::Local<'s, v8::Value>, prop: &Prop) -> v8::PropertyDescriptor {
  let mut descriptor = v8::PropertyDescriptor::new_from_value_writable(value, prop.writable());
  descriptor.set_enumerable(prop.enumerable());
  descriptor.set_configurable(prop.configurable());
  descriptor
}

fn namespace_object<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str, namespace: &shape::Namespace) -> v8::Local<'s, v8::Object> {
  let object = v8::Object::new(scope);
  let iface = iface_id("Window").unwrap();
  for prop in &namespace.props {
    let member = prop.name();
    let property_key = key(scope, member);
    match &prop.2 {
      Info::Func(function) => {
        let id = REGISTRY.with(|registry| {
          let mut registry = registry.borrow_mut();
          let handler = crate::impls::lookup(name, member, Kind::StaticMethod);
          registry.members.push(Member { iface, name: format!("{name}.{member}"), kind: Kind::StaticMethod, length: function.l, handler, ordered: false, promise: false });
          registry.members.len() - 1
        });
        if let Some(value) = member_template(scope, id, None, &function.n).get_function(scope) {
          object.define_property(scope, property_key, &data_descriptor(value.into(), prop));
        }
      }
      Info::Accessor { .. } => {
        let id = REGISTRY.with(|registry| {
          let mut registry = registry.borrow_mut();
          let handler = crate::impls::lookup(name, member, Kind::StaticGet);
          registry.members.push(Member { iface, name: format!("{name}.{member}"), kind: Kind::StaticGet, length: 0, handler, ordered: false, promise: false });
          registry.members.len() - 1
        });
        let undefined = v8::undefined(scope).into();
        let getter = member_template(scope, id, None, &format!("get {member}")).get_function(scope).map(Into::into).unwrap_or(undefined);
        let mut descriptor = v8::PropertyDescriptor::new_from_get_set(getter, undefined);
        descriptor.set_enumerable(prop.enumerable());
        descriptor.set_configurable(prop.configurable());
        object.define_property(scope, property_key, &descriptor);
      }
      other => {
        if let Some(value) = primitive(scope, other) {
          object.define_property(scope, property_key, &data_descriptor(value, prop));
        }
      }
    }
  }
  let _ = namespace.tag.as_str();
  object
}

pub fn member_label(id: usize) -> String {
  REGISTRY.with(|registry| {
    let registry = registry.borrow();
    let member = &registry.members[id];
    format!("{}.{}", registry.ifaces[member.iface].name, member.name)
  })
}
