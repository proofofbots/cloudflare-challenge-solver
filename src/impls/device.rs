use super::util::*;
use crate::bindings::{v8_str, Kind, Res, Throw};
use crate::dom::{ObjId, RealmId};
use crate::h;
use crate::host::{self, with, Backing};
use crate::impls::Entry;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

fn illegal() -> Throw {
  Throw::Type("Illegal invocation".into())
}

pub fn resolved<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> v8::Local<'s, v8::Value> {
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  resolver.resolve(scope, value);
  resolver.get_promise(scope).into()
}

pub fn rejected<'s>(scope: &mut v8::PinScope<'s, '_>, error: v8::Local<'s, v8::Value>) -> v8::Local<'s, v8::Value> {
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  resolver.reject(scope, error);
  resolver.get_promise(scope).into()
}

pub fn resolve_with<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>, value: v8::Local<'s, v8::Value>) -> Res {
  let promise = resolved(scope, value);
  rv.set(promise);
  Ok(())
}

pub fn resolve_undefined<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>) -> Res {
  let value = v8::undefined(scope).into();
  resolve_with(scope, rv, value)
}

pub fn type_error<'s>(scope: &mut v8::PinScope<'s, '_>, message: &str) -> v8::Local<'s, v8::Value> {
  let text = v8_str(scope, message);
  v8::Exception::type_error(scope, text)
}

pub fn reject_type<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>, message: &str) -> Res {
  let error = type_error(scope, message);
  let promise = rejected(scope, error);
  rv.set(promise);
  Ok(())
}

pub fn reject_dom<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>, name: &str, message: &str) -> Res {
  let error = crate::impls::dom_exception(scope, name, message);
  let promise = rejected(scope, error);
  rv.set(promise);
  Ok(())
}

pub fn object_with<'s>(scope: &mut v8::PinScope<'s, '_>, fields: &[(&str, v8::Local<'s, v8::Value>)]) -> v8::Local<'s, v8::Object> {
  let object = v8::Object::new(scope);
  for (name, value) in fields {
    set_prop(scope, object, name, *value);
  }
  object
}

pub fn boolean<'s>(scope: &mut v8::PinScope<'s, '_>, value: bool) -> v8::Local<'s, v8::Value> {
  v8::Boolean::new(scope, value).into()
}

pub fn number<'s>(scope: &mut v8::PinScope<'s, '_>, value: f64) -> v8::Local<'s, v8::Value> {
  v8::Number::new(scope, value).into()
}

pub fn string<'s>(scope: &mut v8::PinScope<'s, '_>, value: &str) -> v8::Local<'s, v8::Value> {
  v8_str(scope, value).into()
}

pub fn opt_string<'s>(scope: &mut v8::PinScope<'s, '_>, value: Option<&str>) -> v8::Local<'s, v8::Value> {
  match value {
    Some(text) => v8_str(scope, text).into(),
    None => v8::null(scope).into(),
  }
}

pub fn opt_number<'s>(scope: &mut v8::PinScope<'s, '_>, value: Option<f64>) -> v8::Local<'s, v8::Value> {
  match value {
    Some(value) => v8::Number::new(scope, value).into(),
    None => v8::null(scope).into(),
  }
}

pub fn field<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> Option<v8::Local<'s, v8::Value>> {
  if !dict.is_object() {
    return None;
  }
  let object = dict.to_object(scope)?;
  get_prop(scope, object, name).filter(|value| !value.is_undefined())
}

pub fn field_string<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> Option<String> {
  field(scope, dict, name).map(|value| value.to_rust_string_lossy(scope))
}

pub fn field_bool<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> Option<bool> {
  field(scope, dict, name).map(|value| value.boolean_value(scope))
}

pub fn field_f64<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> Option<f64> {
  field(scope, dict, name).and_then(|value| value.number_value(scope))
}

pub fn property<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> v8::Local<'s, v8::Value> {
  field(scope, dict, name).unwrap_or_else(|| v8::undefined(scope).into())
}

fn property_string<'s>(scope: &mut v8::PinScope<'s, '_>, dict: v8::Local<'s, v8::Value>, name: &str) -> String {
  let value = property(scope, dict, name);
  value.to_rust_string_lossy(scope)
}

pub fn obj_value<'s>(scope: &mut v8::PinScope<'s, '_>, id: ObjId) -> v8::Local<'s, v8::Value> {
  crate::impls::events::obj_value(scope, id)
}

pub fn buffer_source(value: v8::Local<v8::Value>) -> Option<Vec<u8>> {
  if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
    let mut bytes = vec![0u8; view.byte_length()];
    view.copy_contents(&mut bytes);
    return Some(bytes);
  }
  if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
    return Some(crate::impls::frames::buffer_bytes(buffer));
  }
  None
}

pub fn buffer_region(value: v8::Local<v8::Value>) -> Option<(*mut u8, usize)> {
  if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
    return Some((view.data() as *mut u8, view.byte_length()));
  }
  if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
    let length = buffer.byte_length();
    return Some((buffer.data().map(|data| data.as_ptr() as *mut u8).unwrap_or(std::ptr::null_mut()), length));
  }
  None
}

pub fn write_region(region: (*mut u8, usize), offset: usize, bytes: &[u8]) {
  let (pointer, length) = region;
  if pointer.is_null() || offset >= length {
    return;
  }
  let count = bytes.len().min(length - offset);
  unsafe {
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.add(offset), count);
  }
}

pub fn random_below(limit: u32) -> u32 {
  let mut bytes = [0u8; 4];
  crate::impls::misc::random_bytes(&mut bytes);
  u32::from_be_bytes(bytes) % limit.max(1)
}

thread_local! {
  static DELAYED: RefCell<HashMap<u32, host::TaskFn>> = RefCell::new(HashMap::new());
  static NEXT_DELAYED: Cell<u32> = const { Cell::new(1) };
  static TIMER_TASKS: RefCell<HashMap<u32, u32>> = RefCell::new(HashMap::new());
}

fn run_delayed<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, args: v8::FunctionCallbackArguments<'s>, _rv: v8::ReturnValue<'s, v8::Value>) {
  let key = v8::Local::<v8::Integer>::try_from(args.data()).map(|data| data.value() as u32).unwrap_or(0);
  let task = DELAYED.with(|tasks| tasks.borrow_mut().remove(&key));
  if let Some(task) = task {
    task(scope);
  }
}

pub fn schedule<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, delay: f64, task: host::TaskFn) -> u32 {
  let key = NEXT_DELAYED.with(|next| {
    let key = next.get();
    next.set(key + 1);
    key
  });
  DELAYED.with(|tasks| tasks.borrow_mut().insert(key, task));
  let data = v8::Integer::new_from_unsigned(scope, key);
  let function = v8::Function::builder(run_delayed).data(data.into()).build(scope).expect("delayed task function");
  let callback: v8::Local<v8::Value> = function.into();
  let timer = host::Timer { realm, callback: v8::Global::new(scope, callback), args: Vec::new(), interval: None, nesting: 0 };
  let id = host::add_timer(timer, delay);
  TIMER_TASKS.with(|map| map.borrow_mut().insert(id, key));
  id
}

pub fn cancel(timer: u32) {
  host::clear_timer(timer);
  if let Some(key) = TIMER_TASKS.with(|map| map.borrow_mut().remove(&timer)) {
    DELAYED.with(|tasks| tasks.borrow_mut().remove(&key));
  }
}

fn receiver_realm<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> RealmId {
  crate::impls::window::realm_for_receiver(scope, args)
}

pub struct MediaType {
  pub container: String,
  pub codecs: Vec<String>,
}

fn codecs_parameter(parameter: &str) -> Option<&str> {
  let head = parameter.get(..6)?;
  if !head.eq_ignore_ascii_case("codecs") {
    return None;
  }
  let rest = parameter[6..].trim_start();
  let rest = rest.strip_prefix('=')?.trim_start();
  let rest = rest.strip_prefix('"').unwrap_or(rest);
  let end = rest.find('"').unwrap_or(rest.len());
  let (value, tail) = rest.split_at(end);
  if tail.is_empty() || tail == "\"" { Some(value) } else { None }
}

pub fn parse_media_type(text: &str) -> Option<MediaType> {
  let mut parts = text.split(';').map(str::trim);
  let essence = parts.next().unwrap_or("");
  let (top, sub) = essence.split_once('/')?;
  if top.is_empty() || !top.chars().all(|character| character.is_ascii_alphabetic()) || sub.is_empty() || !sub.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '+' | '-')) {
    return None;
  }
  let mut codecs = Vec::new();
  for parameter in parts {
    if let Some(list) = codecs_parameter(parameter) {
      codecs = list.split(',').map(str::trim).filter(|codec| !codec.is_empty()).map(String::from).collect();
    }
  }
  Some(MediaType { container: essence.to_ascii_lowercase(), codecs })
}

fn is_aac(codec: &str) -> bool {
  matches!(codec, "mp4a.40.2" | "mp4a.40.5" | "mp4a.40.29")
}

fn video_codec(codec: &str) -> bool {
  ["avc1.", "avc3.", "av01.", "vp09."].iter().any(|prefix| codec.starts_with(prefix))
}

fn file_audio(container: &str, codec: &str) -> Option<bool> {
  Some(match container {
    "audio/mp4" => is_aac(codec) || matches!(codec, "opus" | "flac"),
    "audio/webm" => matches!(codec, "opus" | "vorbis"),
    "audio/ogg" => matches!(codec, "opus" | "vorbis" | "flac"),
    "audio/mpeg" => codec == "mp3",
    "audio/wav" => codec == "1",
    "audio/flac" => codec == "flac",
    _ => return None,
  })
}

fn file_video(container: &str, codec: &str) -> Option<bool> {
  Some(match container {
    "video/mp4" => video_codec(codec),
    "video/webm" => matches!(codec, "vp8" | "vp9") || codec.starts_with("vp09.") || codec.starts_with("av01."),
    _ => return None,
  })
}

fn media_source_codec(container: &str, codec: &str) -> Option<bool> {
  Some(match container {
    "audio/mp4" => is_aac(codec) || matches!(codec, "mp4a.67" | "mp4a.69" | "mp4a.6b" | "opus" | "flac"),
    "video/mp4" => video_codec(codec) || is_aac(codec) || matches!(codec, "opus" | "flac"),
    "audio/webm" => matches!(codec, "opus" | "vorbis"),
    "video/webm" => matches!(codec, "vp8" | "vp9" | "opus" | "vorbis") || codec.starts_with("vp09.") || codec.starts_with("av01."),
    "audio/mpeg" => codec == "mp3",
    _ => return None,
  })
}

fn decodable(content_type: &str, table: fn(&str, &str) -> Option<bool>) -> Option<bool> {
  let parsed = parse_media_type(content_type)?;
  if table(&parsed.container, "").is_none() {
    return Some(false);
  }
  Some(parsed.codecs.iter().all(|codec| table(&parsed.container, codec) == Some(true)))
}

pub fn media_source_supports(text: &str) -> bool {
  if let Some(known) = crate::machine::value("mediaSourceTypes").and_then(|types| types.get(text)).and_then(|value| value.as_bool()) {
    return known;
  }
  let Some(parsed) = parse_media_type(text) else { return false };
  if media_source_codec(&parsed.container, "").is_none() {
    return false;
  }
  if parsed.codecs.is_empty() {
    return parsed.container == "audio/mpeg";
  }
  parsed.codecs.iter().all(|codec| media_source_codec(&parsed.container, codec) == Some(true))
}

fn capability_result<'s>(scope: &mut v8::PinScope<'s, '_>, power_efficient: bool, smooth: bool, supported: bool) -> v8::Local<'s, v8::Value> {
  let power_efficient = boolean(scope, power_efficient);
  let smooth = boolean(scope, smooth);
  let supported = boolean(scope, supported);
  object_with(scope, &[("powerEfficient", power_efficient), ("smooth", smooth), ("supported", supported)]).into()
}

h!(decoding_info(scope, args, rv) {
  host::this_obj(scope, args)?;
  let prefix = "Failed to execute 'decodingInfo' on 'MediaCapabilities': ";
  if args.length() == 0 {
    return reject_type(scope, rv, &format!("{prefix}1 argument required, but only 0 present."));
  }
  let configuration = args.get(0);
  if !configuration.is_object() {
    return reject_type(scope, rv, &format!("{prefix}parameter 1 is not of type 'object'."));
  }
  let configuration: v8::Local<v8::Value> = configuration.to_object(scope).and_then(|object| crate::dictionaries::snapshot_of(scope, object)).map(Into::into).unwrap_or(configuration);
  let kind = property_string(scope, configuration, "type");
  if !matches!(kind.as_str(), "file" | "media-source" | "webrtc") {
    return reject_type(scope, rv, &format!("{prefix}Failed to read the 'type' property from 'MediaDecodingConfiguration': The provided value '{kind}' is not a valid enum value of type MediaDecodingType."));
  }
  let audio = property(scope, configuration, "audio");
  let video = property(scope, configuration, "video");
  let has_audio = audio.boolean_value(scope);
  let has_video = video.boolean_value(scope);
  if !has_audio && !has_video {
    return reject_type(scope, rv, &format!("{prefix}The configuration dictionary has neither |video| nor |audio| specified and needs at least one of them."));
  }
  let audio_supported = if has_audio { decodable(&property_string(scope, audio, "contentType"), file_audio) } else { Some(true) };
  let video_supported = if has_video { decodable(&property_string(scope, video, "contentType"), file_video) } else { Some(true) };
  let Some(audio_supported) = audio_supported else {
    return reject_type(scope, rv, &format!("{prefix}The audio configuration dictionary is not valid."));
  };
  let Some(video_supported) = video_supported else {
    return reject_type(scope, rv, &format!("{prefix}The video configuration dictionary is not valid."));
  };
  let supported = audio_supported && video_supported;
  let key = v8::json::stringify(scope, configuration).map(|text| text.to_rust_string_lossy(scope)).unwrap_or_default();
  let key: serde_json::Value = serde_json::from_str(&key).unwrap_or_default();
  let recorded = crate::machine::value("decodingInfo").and_then(|table| table.as_object()).and_then(|table| table.iter().find(|(recorded, _)| serde_json::from_str::<serde_json::Value>(recorded).ok().as_ref() == Some(&key)).map(|(_, known)| known));
  if let Some(known) = recorded.filter(|known| known.get("error").is_none()) {
    let flag = |name: &str| known[name].as_bool().unwrap_or(false);
    let value = capability_result(scope, flag("powerEfficient"), flag("smooth"), flag("supported"));
    return resolve_with(scope, rv, value);
  }
  let value = capability_result(scope, supported && !has_video, supported, supported);
  resolve_with(scope, rv, value)
});

h!(encoding_info(scope, args, rv) {
  host::this_obj(scope, args)?;
  let value = capability_result(scope, false, false, false);
  resolve_with(scope, rv, value)
});

h!(enumerate_devices(scope, args, rv) {
  host::this_obj(scope, args)?;
  let realm = crate::impls::window::realm_for_receiver(scope, args);
  let recorded = crate::machine::value("mediaDevices").and_then(|value| value.as_array()).cloned().unwrap_or_default();
  let items: Vec<v8::Local<v8::Value>> = recorded
    .iter()
    .map(|device| {
      let text = |key: &str| device[key].as_str().unwrap_or("").to_string();
      let kind = text("kind");
      let iface = if kind.ends_with("input") { "InputDeviceInfo" } else { "MediaDeviceInfo" };
      host::wrap_new(scope, Backing::Data(Box::new(DeviceData { device_id: text("deviceId"), kind, label: text("label"), group_id: text("groupId") })), realm, iface).into()
    })
    .collect();
  let devices = v8::Array::new_with_elements(scope, &items).into();
  resolve_with(scope, rv, devices)
});

h!(supported_constraints(scope, args, rv) {
  host::this_obj(scope, args)?;
  let object = v8::Object::new(scope);
  for name in ["aspectRatio", "autoGainControl", "channelCount", "deviceId", "echoCancellation", "facingMode", "frameRate", "groupId", "height", "noiseSuppression", "sampleRate", "sampleSize", "width"] {
    let value = boolean(scope, true);
    set_prop(scope, object, name, value);
  }
  rv.set(object.into());
  Ok(())
});

h!(capture_denied(scope, args, rv) {
  host::this_obj(scope, args)?;
  reject_dom(scope, rv, "NotAllowedError", "Permission denied")
});

h!(media_source_constructor(scope, args, rv) {
  host::adopt_this(scope, args.this(), Backing::Plain);
  Ok(())
});

h!(media_source_is_type_supported(scope, args, rv) {
  need(args, 1, "isTypeSupported", "MediaSource")?;
  let kind = arg_string(scope, args, 0)?;
  rv.set_bool(media_source_supports(&kind));
  Ok(())
});

h!(true_getter(scope, args, rv) {
  rv.set_bool(true);
  Ok(())
});

h!(undefined_method(scope, args, rv) {
  Ok(())
});

const PERMISSION_NAMES: [&str; 27] = [
  "accelerometer",
  "ambient-light-sensor",
  "background-fetch",
  "background-sync",
  "camera",
  "clipboard-read",
  "clipboard-write",
  "display-capture",
  "geolocation",
  "gyroscope",
  "idle-detection",
  "keyboard-lock",
  "local-fonts",
  "magnetometer",
  "microphone",
  "midi",
  "notifications",
  "payment-handler",
  "periodic-background-sync",
  "persistent-storage",
  "pointer-lock",
  "push",
  "screen-wake-lock",
  "speaker-selection",
  "storage-access",
  "top-level-storage-access",
  "window-management",
];

const GRANTED_BY_DEFAULT: [&str; 7] = ["accelerometer", "gyroscope", "magnetometer", "background-sync", "clipboard-write", "payment-handler", "midi"];

struct PermissionData {
  name: String,
  state: &'static str,
}

fn context_label(mut realm: RealmId) -> &'static str {
  loop {
    let (label, parent) = with(|host| {
      let entry = &host.realms[realm as usize];
      (entry.label, entry.parent)
    });
    if label == "page" || label == "iframe" {
      return label;
    }
    match parent {
      Some(parent) => realm = parent,
      None => return "page",
    }
  }
}

fn permission_state(name: &str, context: &str) -> &'static str {
  if matches!(name, "geolocation" | "camera" | "microphone") {
    return "denied";
  }
  if name != "notifications" {
    if let Some(state) = crate::machine::value("permissionStates").and_then(|states| states.get(name)).and_then(|state| state.as_str()).filter(|state| matches!(*state, "granted" | "denied" | "prompt")) {
      return state;
    }
  }
  if context == "iframe" && name == "notifications" {
    return "denied";
  }
  if GRANTED_BY_DEFAULT.contains(&name) { "granted" } else { "prompt" }
}

h!(permissions_query(scope, args, rv) {
  host::this_obj(scope, args)?;
  let prefix = "Failed to execute 'query' on 'Permissions': ";
  if args.length() == 0 {
    return reject_type(scope, rv, &format!("{prefix}1 argument required, but only 0 present."));
  }
  let descriptor = args.get(0);
  if !descriptor.is_object() {
    return reject_type(scope, rv, &format!("{prefix}parameter 1 is not of type 'object'."));
  }
  let name = property_string(scope, descriptor, "name");
  if !PERMISSION_NAMES.contains(&name.as_str()) {
    return reject_type(scope, rv, &format!("{prefix}Failed to read the 'name' property from 'PermissionDescriptor': The provided value '{name}' is not a valid enum value of type PermissionName."));
  }
  let realm = receiver_realm(scope, args);
  let state = permission_state(&name, context_label(realm));
  let reported = match name.as_str() {
    "camera" => "video_capture".to_string(),
    "microphone" => "audio_capture".to_string(),
    _ => name,
  };
  let status = host::wrap_new(scope, Backing::Data(Box::new(PermissionData { name: reported, state })), realm, "PermissionStatus");
  resolve_with(scope, rv, status.into())
});

h!(permission_name(scope, args, rv) {
  let name = host::this_data::<PermissionData, _>(scope, args, |data| data.name.clone())?;
  set_str(scope, rv, &name)
});

h!(permission_state_getter(scope, args, rv) {
  let state = host::this_data::<PermissionData, _>(scope, args, |data| data.state)?;
  set_str(scope, rv, state)
});

struct PluginRecord {
  name: String,
  filename: String,
  description: String,
}

struct MimeRecord {
  mime_type: String,
  suffixes: String,
  description: String,
}

fn plugin_records() -> &'static (Vec<PluginRecord>, Vec<MimeRecord>) {
  crate::machine::memo(crate::machine::Slot::Plugins, || {
    let data: serde_json::Value = serde_json::from_value(crate::machine::file("plugins.json")).unwrap();
    let text = |item: &serde_json::Value, key: &str| item.get(key).and_then(|value| value.as_str()).unwrap_or("").to_string();
    let plugins = data["plugins"].as_array().map(|items| items.iter().map(|item| PluginRecord { name: text(item, "name"), filename: text(item, "filename"), description: text(item, "description") }).collect()).unwrap_or_default();
    let mime_types = data["mimeTypes"].as_array().map(|items| items.iter().map(|item| MimeRecord { mime_type: text(item, "type"), suffixes: text(item, "suffixes"), description: text(item, "description") }).collect()).unwrap_or_default();
    (plugins, mime_types)
  })
}

struct PluginArrayData(Vec<ObjId>);
struct MimeTypeArrayData(Vec<ObjId>);

struct PluginData {
  name: String,
  filename: String,
  description: String,
  mime_types: Vec<ObjId>,
}

struct MimeTypeData {
  mime_type: String,
  suffixes: String,
  description: String,
  plugin: ObjId,
}

fn collection_items(id: ObjId) -> Option<Vec<ObjId>> {
  if let Some(items) = host::data_ref::<PluginArrayData, _>(id, |data| data.0.clone()) {
    return Some(items);
  }
  if let Some(items) = host::data_ref::<MimeTypeArrayData, _>(id, |data| data.0.clone()) {
    return Some(items);
  }
  host::data_ref::<PluginData, _>(id, |data| data.mime_types.clone())
}

fn item_key(id: ObjId) -> String {
  if let Some(name) = host::data_ref::<PluginData, _>(id, |data| data.name.clone()) {
    return name;
  }
  host::data_ref::<MimeTypeData, _>(id, |data| data.mime_type.clone()).unwrap_or_default()
}

fn define_named<'s>(scope: &mut v8::PinScope<'s, '_>, collection: v8::Local<'s, v8::Object>, items: &[ObjId]) {
  for item in items {
    let key = v8_str(scope, &item_key(*item));
    let value = obj_value(scope, *item);
    collection.define_own_property(scope, key.into(), value, v8::PropertyAttribute::DONT_ENUM | v8::PropertyAttribute::READ_ONLY);
  }
}

fn mime_type_objects(plugin: ObjId, realm: RealmId) -> Vec<ObjId> {
  plugin_records().1.iter().map(|record| host::add_object(Backing::Data(Box::new(MimeTypeData { mime_type: record.mime_type.clone(), suffixes: record.suffixes.clone(), description: record.description.clone(), plugin })), realm)).collect()
}

pub fn plugin_collections<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId) -> (ObjId, ObjId) {
  let existing = with(|host| {
    let singletons = &host.realms[realm as usize].singletons;
    Some((*singletons.get("plugins")?, *singletons.get("mimeTypes")?))
  });
  if let Some(ids) = existing {
    return ids;
  }
  let plugins: Vec<ObjId> = plugin_records().0.iter().map(|record| host::add_object(Backing::Data(Box::new(PluginData { name: record.name.clone(), filename: record.filename.clone(), description: record.description.clone(), mime_types: Vec::new() })), realm)).collect();
  for plugin in &plugins {
    let mime_types = mime_type_objects(*plugin, realm);
    host::data_mut::<PluginData, _>(*plugin, |data| data.mime_types = mime_types);
  }
  let first = plugins.first().copied().unwrap_or(0);
  let array_mime_types = mime_type_objects(first, realm);
  let plugin_array = host::add_object(Backing::Data(Box::new(PluginArrayData(plugins.clone()))), realm);
  let mime_type_array = host::add_object(Backing::Data(Box::new(MimeTypeArrayData(array_mime_types.clone()))), realm);
  with(|host| {
    let singletons = &mut host.realms[realm as usize].singletons;
    singletons.insert("plugins", plugin_array);
    singletons.insert("mimeTypes", mime_type_array);
  });
  for plugin in &plugins {
    let mime_types = host::data_ref::<PluginData, _>(*plugin, |data| data.mime_types.clone()).unwrap_or_default();
    for mime_type in &mime_types {
      host::create_wrapper(scope, *mime_type, "MimeType");
    }
    let wrapper = host::create_wrapper(scope, *plugin, "Plugin");
    define_named(scope, wrapper, &mime_types);
  }
  for mime_type in &array_mime_types {
    host::create_wrapper(scope, *mime_type, "MimeType");
  }
  let wrapper = host::create_wrapper(scope, plugin_array, "PluginArray");
  define_named(scope, wrapper, &plugins);
  let wrapper = host::create_wrapper(scope, mime_type_array, "MimeTypeArray");
  define_named(scope, wrapper, &array_mime_types);
  (plugin_array, mime_type_array)
}

pub fn indexed<'s>(scope: &mut v8::PinScope<'s, '_>, id: ObjId, index: u32) -> Option<Option<v8::Local<'s, v8::Value>>> {
  let items = collection_items(id)?;
  Some(items.get(index as usize).map(|item| obj_value(scope, *item)))
}

pub fn length(id: ObjId) -> Option<u32> {
  collection_items(id).map(|items| items.len() as u32)
}

h!(navigator_plugins(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  let (plugins, _) = plugin_collections(scope, realm);
  rv.set(obj_value(scope, plugins));
  Ok(())
});

h!(navigator_mime_types(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  let (_, mime_types) = plugin_collections(scope, realm);
  rv.set(obj_value(scope, mime_types));
  Ok(())
});

h!(collection_length(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let items = collection_items(id).ok_or_else(illegal)?;
  rv.set_uint32(items.len() as u32);
  Ok(())
});

h!(collection_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let items = collection_items(id).ok_or_else(illegal)?;
  need(args, 1, "item", &collection_iface(id))?;
  let index = arg_u32(scope, args, 0)?;
  match items.get(index as usize) {
    Some(item) => rv.set(obj_value(scope, *item)),
    None => rv.set_null(),
  }
  Ok(())
});

h!(collection_named_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let items = collection_items(id).ok_or_else(illegal)?;
  need(args, 1, "namedItem", &collection_iface(id))?;
  let name = arg_string(scope, args, 0)?;
  match items.into_iter().find(|item| item_key(*item) == name) {
    Some(item) => rv.set(obj_value(scope, item)),
    None => rv.set_null(),
  }
  Ok(())
});

fn collection_iface(id: ObjId) -> String {
  if host::data_ref::<PluginArrayData, _>(id, |_| ()).is_some() {
    return "PluginArray".into();
  }
  if host::data_ref::<MimeTypeArrayData, _>(id, |_| ()).is_some() {
    return "MimeTypeArray".into();
  }
  "Plugin".into()
}

h!(plugin_field(scope, args, rv) {
  let name = member_name(args);
  let value = host::this_data::<PluginData, _>(scope, args, |data| match name.as_str() {
    "name" => data.name.clone(),
    "filename" => data.filename.clone(),
    _ => data.description.clone(),
  })?;
  set_str(scope, rv, &value)
});

h!(mime_type_field(scope, args, rv) {
  let name = member_name(args);
  let value = host::this_data::<MimeTypeData, _>(scope, args, |data| match name.as_str() {
    "type" => data.mime_type.clone(),
    "suffixes" => data.suffixes.clone(),
    _ => data.description.clone(),
  })?;
  set_str(scope, rv, &value)
});

h!(mime_type_plugin(scope, args, rv) {
  let plugin = host::this_data::<MimeTypeData, _>(scope, args, |data| data.plugin)?;
  rv.set(obj_value(scope, plugin));
  Ok(())
});

h!(get_battery(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  let manager = crate::impls::window::singleton(scope, realm, "battery", "BatteryManager", || Backing::Plain);
  resolve_with(scope, rv, manager.into())
});

h!(battery_value(scope, args, rv) {
  host::this_obj(scope, args)?;
  let name = member_name(args);
  let battery = crate::drift::battery();
  match name.as_str() {
    "charging" => rv.set_bool(battery.charging),
    "chargingTime" => rv.set_double(battery.charging_time),
    "dischargingTime" => rv.set_double(battery.discharging_time),
    _ => rv.set_double(battery.level),
  }
  Ok(())
});

h!(get_gamepads(scope, args, rv) {
  host::this_obj(scope, args)?;
  let slots: Vec<v8::Local<v8::Value>> = (0..8).map(|_| v8::null(scope).into()).collect();
  rv.set(v8::Array::new_with_elements(scope, &slots).into());
  Ok(())
});

h!(storage_buckets(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  let manager = crate::impls::window::singleton(scope, realm, "storageBuckets", "StorageBucketManager", || Backing::Plain);
  rv.set(manager.into());
  Ok(())
});

fn keyboard_layout() -> &'static Vec<(String, String)> {
  crate::machine::memo(crate::machine::Slot::KeyboardLayout, || serde_json::from_value(crate::machine::file("keyboard-layout-us.json")).unwrap())
}

struct LayoutMapData(v8::Global<v8::Map>);

fn layout_map<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> Result<v8::Local<'s, v8::Map>, Throw> {
  let map = host::this_data::<LayoutMapData, _>(scope, args, |data| data.0.clone())?;
  Ok(v8::Local::new(scope, &map))
}

h!(get_layout_map(scope, args, rv) {
  host::this_obj(scope, args)?;
  let realm = receiver_realm(scope, args);
  let context = host::context_of(scope, realm);
  let map = {
    let scope = &mut v8::ContextScope::new(scope, context);
    let map = v8::Map::new(scope);
    for (code, key) in keyboard_layout() {
      let code = v8_str(scope, code).into();
      let key = v8_str(scope, key).into();
      map.set(scope, code, key);
    }
    map
  };
  let global = v8::Global::new(scope, map);
  let object = host::wrap_new(scope, Backing::Data(Box::new(LayoutMapData(global))), realm, "KeyboardLayoutMap");
  resolve_with(scope, rv, object.into())
});

h!(keyboard_lock(scope, args, rv) {
  host::this_obj(scope, args)?;
  resolve_undefined(scope, rv)
});

h!(layout_size(scope, args, rv) {
  let map = layout_map(scope, args)?;
  rv.set_uint32(map.size() as u32);
  Ok(())
});

h!(layout_get(scope, args, rv) {
  let map = layout_map(scope, args)?;
  need(args, 1, "get", "KeyboardLayoutMap")?;
  let key = arg_string(scope, args, 0)?;
  let key = v8_str(scope, &key).into();
  match map.get(scope, key) {
    Some(value) => rv.set(value),
    None => return Err(Throw::Pending),
  }
  Ok(())
});

h!(layout_has(scope, args, rv) {
  let map = layout_map(scope, args)?;
  need(args, 1, "has", "KeyboardLayoutMap")?;
  let key = arg_string(scope, args, 0)?;
  let key = v8_str(scope, &key).into();
  rv.set_bool(map.has(scope, key).unwrap_or(false));
  Ok(())
});

fn layout_pairs<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, source: v8::Local<'s, v8::Object>) -> Result<crate::impls::iterators::Pairs<'s>, Throw> {
  let id = host::obj_id(scope, source).ok_or_else(illegal)?;
  let map = host::data_ref::<LayoutMapData, _>(id, |data| data.0.clone()).ok_or_else(illegal)?;
  let map = v8::Local::new(scope, &map);
  let entries = map.as_array(scope);
  let mut out = Vec::new();
  let mut index = 0;
  while index + 1 < entries.length() {
    let key = entries.get_index(scope, index).ok_or(Throw::Pending)?;
    let value = entries.get_index(scope, index + 1).ok_or(Throw::Pending)?;
    out.push((key, value));
    index += 2;
  }
  Ok(out)
}

h!(layout_iterate(scope, args, rv) {
  crate::impls::iterators::iterate(scope, args, rv, "KeyboardLayoutMap", layout_pairs)
});

h!(layout_for_each(scope, args, rv) {
  let map = layout_map(scope, args)?;
  need(args, 1, "forEach", "KeyboardLayoutMap")?;
  let callback = v8::Local::<v8::Function>::try_from(args.get(0)).map_err(|_| Throw::Type("Failed to execute 'forEach' on 'KeyboardLayoutMap': The callback provided as parameter 1 is not a function.".into()))?;
  let this_argument = args.get(1);
  let entries = map.as_array(scope);
  let owner: v8::Local<v8::Value> = args.this().into();
  let mut index = 0;
  while index + 1 < entries.length() {
    let key = entries.get_index(scope, index).ok_or(Throw::Pending)?;
    let value = entries.get_index(scope, index + 1).ok_or(Throw::Pending)?;
    callback.call(scope, this_argument, &[value, key, owner]).ok_or(Throw::Pending)?;
    index += 2;
  }
  Ok(())
});

h!(connection_value(scope, args, rv) {
  host::this_obj(scope, args)?;
  let name = member_name(args);
  let connection = crate::drift::connection();
  match name.as_str() {
    "downlink" => rv.set_double(connection.downlink),
    "effectiveType" => rv.set(v8_str(scope, connection.effective_type).into()),
    "rtt" => rv.set_double(connection.rtt),
    "saveData" => rv.set_bool(connection.save_data),
    "type" => {
      let kind = crate::machine::value("connection").and_then(|value| value.get("type")).and_then(|value| value.as_str()).unwrap_or("wifi");
      rv.set(v8_str(scope, kind).into());
    }
    _ => rv.set_double(f64::INFINITY),
  }
  Ok(())
});

struct NotificationData {
  title: String,
  fields: Vec<(&'static str, String)>,
  timestamp: f64,
}

const NOTIFICATION_STRINGS: [&str; 7] = ["dir", "lang", "body", "tag", "icon", "badge", "image"];

h!(notification_constructor(scope, args, rv) {
  if args.length() == 0 {
    return Err(Throw::Type("Failed to construct 'Notification': 1 argument required, but only 0 present.".into()));
  }
  let title = arg_string(scope, args, 0)?;
  let options = args.get(1);
  let mut fields = Vec::new();
  for name in NOTIFICATION_STRINGS {
    if let Some(value) = field_string(scope, options, name) {
      fields.push((name, value));
    }
  }
  host::adopt_this(scope, args.this(), Backing::Data(Box::new(NotificationData { title, fields, timestamp: host::now_epoch_ms().floor() })));
  Ok(())
});

h!(notification_permission(scope, args, rv) {
  set_str(scope, rv, "denied")
});

h!(notification_max_actions(scope, args, rv) {
  rv.set_int32(2);
  Ok(())
});

h!(notification_request_permission(scope, args, rv) {
  let value = string(scope, "denied");
  resolve_with(scope, rv, value)
});

h!(notification_string(scope, args, rv) {
  let name = member_name(args);
  let value = host::this_data::<NotificationData, _>(scope, args, |data| {
    if name == "title" {
      return data.title.clone();
    }
    data.fields.iter().find(|(field, _)| *field == name).map(|(_, value)| value.clone()).unwrap_or_else(|| if name == "dir" { "auto".into() } else { String::new() })
  })?;
  set_str(scope, rv, &value)
});

h!(notification_timestamp(scope, args, rv) {
  let timestamp = host::this_data::<NotificationData, _>(scope, args, |data| data.timestamp)?;
  rv.set_double(timestamp);
  Ok(())
});

h!(notification_flag(scope, args, rv) {
  host::this_data::<NotificationData, _>(scope, args, |_| ())?;
  rv.set_bool(false);
  Ok(())
});

h!(notification_null(scope, args, rv) {
  host::this_data::<NotificationData, _>(scope, args, |_| ())?;
  rv.set_null();
  Ok(())
});

h!(notification_list(scope, args, rv) {
  host::this_data::<NotificationData, _>(scope, args, |_| ())?;
  let array = v8::Array::new(scope, 0);
  array.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
  rv.set(array.into());
  Ok(())
});

struct VoiceData {
  name: String,
  lang: String,
  voice_uri: String,
  local_service: bool,
  default: bool,
}

h!(get_voices(scope, args, rv) {
  host::this_obj(scope, args)?;
  let realm = crate::impls::window::realm_for_receiver(scope, args);
  let cached = with(|host| host.misc.get("voices").and_then(|value| value.downcast_ref::<Vec<(RealmId, Vec<v8::Global<v8::Object>>)>>()).and_then(|list| list.iter().find(|(owner, _)| *owner == realm).map(|(_, voices)| voices.clone())));
  let voices = match cached {
    Some(voices) => voices,
    None => {
      let recorded = crate::machine::value("voices").and_then(|value| value.as_array()).cloned().unwrap_or_default();
      let voices: Vec<v8::Global<v8::Object>> = recorded
        .iter()
        .map(|voice| {
          let text = |key: &str| voice[key].as_str().unwrap_or("").to_string();
          let data = VoiceData { name: text("name"), lang: text("lang"), voice_uri: text("voiceURI"), local_service: voice["localService"].as_bool().unwrap_or(false), default: voice["default"].as_bool().unwrap_or(false) };
          let object = host::wrap_new(scope, Backing::Data(Box::new(data)), realm, "SpeechSynthesisVoice");
          v8::Global::new(scope, object)
        })
        .collect();
      with(|host| {
        let entry = host.misc.entry("voices").or_insert_with(|| Box::new(Vec::<(RealmId, Vec<v8::Global<v8::Object>>)>::new()));
        if let Some(list) = entry.downcast_mut::<Vec<(RealmId, Vec<v8::Global<v8::Object>>)>>() {
          list.push((realm, voices.clone()));
        }
      });
      voices
    }
  };
  let items: Vec<v8::Local<v8::Value>> = voices.iter().map(|voice| v8::Local::new(scope, voice).into()).collect();
  rv.set(v8::Array::new_with_elements(scope, &items).into());
  Ok(())
});

h!(voice_field(scope, args, rv) {
  let name = member_name(args);
  let flag = host::this_data::<VoiceData, _>(scope, args, |voice| match name.as_str() {
    "localService" => Some(voice.local_service),
    "default" => Some(voice.default),
    _ => None,
  })?;
  if let Some(flag) = flag {
    rv.set_bool(flag);
    return Ok(());
  }
  let text = host::this_data::<VoiceData, _>(scope, args, |voice| match name.as_str() {
    "name" => voice.name.clone(),
    "lang" => voice.lang.clone(),
    _ => voice.voice_uri.clone(),
  })?;
  set_str(scope, rv, &text)
});

struct DeviceData {
  device_id: String,
  kind: String,
  label: String,
  group_id: String,
}

h!(device_field(scope, args, rv) {
  let name = member_name(args);
  let text = host::this_data::<DeviceData, _>(scope, args, |device| match name.as_str() {
    "deviceId" => device.device_id.clone(),
    "kind" => device.kind.clone(),
    "label" => device.label.clone(),
    _ => device.group_id.clone(),
  })?;
  set_str(scope, rv, &text)
});

h!(device_to_json(scope, args, rv) {
  let fields = host::this_data::<DeviceData, _>(scope, args, |device| [("deviceId", device.device_id.clone()), ("kind", device.kind.clone()), ("label", device.label.clone()), ("groupId", device.group_id.clone())])?;
  let values: Vec<(&str, v8::Local<v8::Value>)> = fields.iter().map(|(key, value)| (*key, string(scope, value))).collect();
  rv.set(object_with(scope, &values).into());
  Ok(())
});

h!(speech_flag(scope, args, rv) {
  host::this_obj(scope, args)?;
  rv.set_bool(false);
  Ok(())
});

h!(speech_noop(scope, args, rv) {
  host::this_obj(scope, args)?;
  Ok(())
});

h!(summarizer_availability(scope, args, rv) {
  let value = string(scope, crate::machine::value("summarizerAvailability").and_then(|value| value.as_str()).unwrap_or("unavailable"));
  resolve_with(scope, rv, value)
});

h!(summarizer_create(scope, args, rv) {
  reject_dom(scope, rv, "NotSupportedError", "The device is unable to create a session to run the model.")
});

fn storage_quota() -> f64 {
  crate::drift::storage_quota()
}
const NOT_FOUND: &str = "A requested file or directory could not be found at the time an operation was processed.";

#[derive(Default)]
struct StoredDirectory {
  files: Vec<(String, usize)>,
  directories: Vec<(String, usize)>,
}

struct StoredFile {
  bytes: Vec<u8>,
  locked: bool,
}

#[derive(Default)]
struct FileStore {
  directories: Vec<StoredDirectory>,
  files: Vec<StoredFile>,
  roots: HashMap<String, usize>,
}

thread_local! {
  static FILES: RefCell<FileStore> = RefCell::new(FileStore::default());
}

fn root_of(origin: &str) -> usize {
  FILES.with(|store| {
    let mut store = store.borrow_mut();
    if let Some(index) = store.roots.get(origin) {
      return *index;
    }
    store.directories.push(StoredDirectory::default());
    let index = store.directories.len() - 1;
    store.roots.insert(origin.to_string(), index);
    index
  })
}

fn usage_of(store: &FileStore, directory: usize) -> usize {
  let entry = &store.directories[directory];
  entry.files.iter().map(|(_, file)| store.files[*file].bytes.len()).sum::<usize>() + entry.directories.iter().map(|(_, child)| usage_of(store, *child)).sum::<usize>()
}

fn realm_root<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> (RealmId, usize) {
  let realm = receiver_realm(scope, args);
  let origin = with(|host| host.realms[realm as usize].origin.clone());
  (realm, root_of(&origin))
}

struct HandleData {
  directory: bool,
  name: String,
  index: usize,
}

struct SyncHandleData {
  file: usize,
  open: bool,
  cursor: usize,
}

fn handle_object<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, directory: bool, name: String, index: usize) -> v8::Local<'s, v8::Object> {
  let iface = if directory { "FileSystemDirectoryHandle" } else { "FileSystemFileHandle" };
  host::wrap_new(scope, Backing::Data(Box::new(HandleData { directory, name, index })), realm, iface)
}

h!(storage_estimate(scope, args, rv) {
  host::this_obj(scope, args)?;
  let (_, root) = realm_root(scope, args);
  let usage = FILES.with(|store| usage_of(&store.borrow(), root));
  let quota = number(scope, storage_quota());
  let usage = number(scope, usage as f64);
  let details = v8::Object::new(scope).into();
  let value = object_with(scope, &[("quota", quota), ("usage", usage), ("usageDetails", details)]);
  resolve_with(scope, rv, value.into())
});

h!(storage_persisted(scope, args, rv) {
  host::this_obj(scope, args)?;
  let value = boolean(scope, false);
  resolve_with(scope, rv, value)
});

h!(storage_get_directory(scope, args, rv) {
  host::this_obj(scope, args)?;
  let (realm, root) = realm_root(scope, args);
  let handle = handle_object(scope, realm, true, String::new(), root);
  resolve_with(scope, rv, handle.into())
});

h!(handle_kind(scope, args, rv) {
  let directory = host::this_data::<HandleData, _>(scope, args, |data| data.directory)?;
  set_str(scope, rv, if directory { "directory" } else { "file" })
});

h!(handle_name(scope, args, rv) {
  let name = host::this_data::<HandleData, _>(scope, args, |data| data.name.clone())?;
  set_str(scope, rv, &name)
});

h!(handle_is_same_entry(scope, args, rv) {
  let own = host::this_data::<HandleData, _>(scope, args, |data| (data.directory, data.index))?;
  let other = args.get(0).to_object(scope).filter(|_| args.get(0).is_object()).and_then(|object| host::obj_id(scope, object)).and_then(|id| host::data_ref::<HandleData, _>(id, |data| (data.directory, data.index)));
  let value = boolean(scope, other == Some(own));
  resolve_with(scope, rv, value)
});

fn this_directory<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> Result<usize, Throw> {
  match host::this_data::<HandleData, _>(scope, args, |data| (data.directory, data.index))? {
    (true, index) => Ok(index),
    _ => Err(illegal()),
  }
}

fn directory_child<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, rv: &mut v8::ReturnValue<'s, v8::Value>, directory_kind: bool) -> Res {
  let parent = this_directory(scope, args)?;
  let name = arg_string(scope, args, 0)?;
  let create = field_bool(scope, args.get(1), "create").unwrap_or(false);
  let found = FILES.with(|store| {
    let mut store = store.borrow_mut();
    let entries = if directory_kind { &store.directories[parent].directories } else { &store.directories[parent].files };
    if let Some(index) = entries.iter().find(|(entry, _)| *entry == name).map(|(_, index)| *index) {
      return Some(index);
    }
    if !create {
      return None;
    }
    if directory_kind {
      store.directories.push(StoredDirectory::default());
      let index = store.directories.len() - 1;
      store.directories[parent].directories.push((name.clone(), index));
      Some(index)
    } else {
      store.files.push(StoredFile { bytes: Vec::new(), locked: false });
      let index = store.files.len() - 1;
      store.directories[parent].files.push((name.clone(), index));
      Some(index)
    }
  });
  match found {
    Some(index) => {
      let realm = receiver_realm(scope, args);
      let handle = handle_object(scope, realm, directory_kind, name, index);
      resolve_with(scope, rv, handle.into())
    }
    None => reject_dom(scope, rv, "NotFoundError", NOT_FOUND),
  }
}

h!(directory_get_file_handle(scope, args, rv) {
  directory_child(scope, args, rv, false)
});

h!(directory_get_directory_handle(scope, args, rv) {
  directory_child(scope, args, rv, true)
});

h!(directory_remove_entry(scope, args, rv) {
  let parent = this_directory(scope, args)?;
  let name = arg_string(scope, args, 0)?;
  let removed = FILES.with(|store| {
    let mut store = store.borrow_mut();
    let entry = &mut store.directories[parent];
    let before = entry.files.len() + entry.directories.len();
    if let Some(position) = entry.files.iter().position(|(file, _)| *file == name) {
      entry.files.remove(position);
    } else if let Some(position) = entry.directories.iter().position(|(directory, _)| *directory == name) {
      entry.directories.remove(position);
    }
    entry.files.len() + entry.directories.len() < before
  });
  if !removed {
    return reject_dom(scope, rv, "NotFoundError", NOT_FOUND);
  }
  resolve_undefined(scope, rv)
});

fn this_file<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> Result<usize, Throw> {
  match host::this_data::<HandleData, _>(scope, args, |data| (data.directory, data.index))? {
    (false, index) => Ok(index),
    _ => Err(illegal()),
  }
}

h!(file_get_file(scope, args, rv) {
  let file = this_file(scope, args)?;
  let bytes = FILES.with(|store| store.borrow().files[file].bytes.clone());
  let realm = receiver_realm(scope, args);
  let blob = host::wrap_new(scope, Backing::Data(Box::new(crate::impls::misc::BlobData { bytes, kind: String::new() })), realm, "File");
  resolve_with(scope, rv, blob.into())
});

h!(file_create_sync_access_handle(scope, args, rv) {
  let file = this_file(scope, args)?;
  let locked = FILES.with(|store| {
    let mut store = store.borrow_mut();
    let entry = &mut store.files[file];
    let was = entry.locked;
    entry.locked = true;
    was
  });
  if locked {
    return reject_dom(scope, rv, "NoModificationAllowedError", "Access Handles cannot be created if there is another open Access Handle or Writable stream associated with the same file.");
  }
  let realm = receiver_realm(scope, args);
  let handle = host::wrap_new(scope, Backing::Data(Box::new(SyncHandleData { file, open: true, cursor: 0 })), realm, "FileSystemSyncAccessHandle");
  resolve_with(scope, rv, handle.into())
});

fn open_sync_handle<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> Result<(usize, usize), Throw> {
  let (file, open, cursor) = host::this_data::<SyncHandleData, _>(scope, args, |data| (data.file, data.open, data.cursor))?;
  if !open {
    return Err(Throw::Dom("InvalidStateError", "The access handle is closed".into()));
  }
  Ok((file, cursor))
}

fn sync_position<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, cursor: usize) -> usize {
  field_f64(scope, args.get(1), "at").filter(|at| at.is_finite() && *at >= 0.0).map(|at| at as usize).unwrap_or(cursor)
}

h!(sync_read(scope, args, rv) {
  let (file, cursor) = open_sync_handle(scope, args)?;
  let region = buffer_region(args.get(0)).ok_or_else(|| Throw::Type("Failed to execute 'read' on 'FileSystemSyncAccessHandle': parameter 1 is not of type 'ArrayBuffer'.".into()))?;
  let start = sync_position(scope, args, cursor);
  let chunk = FILES.with(|store| {
    let store = store.borrow();
    let bytes = &store.files[file].bytes;
    let begin = start.min(bytes.len());
    let end = start.saturating_add(region.1).min(bytes.len());
    bytes[begin..end].to_vec()
  });
  write_region(region, 0, &chunk);
  host::this_data::<SyncHandleData, _>(scope, args, |data| data.cursor = start + chunk.len())?;
  rv.set_double(chunk.len() as f64);
  Ok(())
});

h!(sync_write(scope, args, rv) {
  let (file, cursor) = open_sync_handle(scope, args)?;
  let source = buffer_source(args.get(0)).ok_or_else(|| Throw::Type("Failed to execute 'write' on 'FileSystemSyncAccessHandle': parameter 1 is not of type 'ArrayBuffer'.".into()))?;
  let start = sync_position(scope, args, cursor);
  FILES.with(|store| {
    let mut store = store.borrow_mut();
    let bytes = &mut store.files[file].bytes;
    if start + source.len() > bytes.len() {
      bytes.resize(start + source.len(), 0);
    }
    bytes[start..start + source.len()].copy_from_slice(&source);
  });
  host::this_data::<SyncHandleData, _>(scope, args, |data| data.cursor = start + source.len())?;
  rv.set_double(source.len() as f64);
  Ok(())
});

h!(sync_truncate(scope, args, rv) {
  let (file, _) = open_sync_handle(scope, args)?;
  let size = arg_f64(scope, args, 0)?;
  let size = if size.is_finite() && size > 0.0 { size as usize } else { 0 };
  FILES.with(|store| store.borrow_mut().files[file].bytes.resize(size, 0));
  host::this_data::<SyncHandleData, _>(scope, args, |data| data.cursor = data.cursor.min(size))?;
  Ok(())
});

h!(sync_get_size(scope, args, rv) {
  let (file, _) = open_sync_handle(scope, args)?;
  let size = FILES.with(|store| store.borrow().files[file].bytes.len());
  rv.set_double(size as f64);
  Ok(())
});

h!(sync_flush(scope, args, rv) {
  open_sync_handle(scope, args)?;
  Ok(())
});

h!(sync_close(scope, args, rv) {
  let file = host::this_data::<SyncHandleData, _>(scope, args, |data| {
    let was_open = data.open;
    data.open = false;
    if was_open { Some(data.file) } else { None }
  })?;
  if let Some(file) = file {
    FILES.with(|store| store.borrow_mut().files[file].locked = false);
  }
  Ok(())
});

h!(sync_mode(scope, args, rv) {
  host::this_data::<SyncHandleData, _>(scope, args, |_| ())?;
  set_str(scope, rv, "readwrite")
});

#[derive(Clone, Copy, PartialEq)]
enum HashKind {
  Sha256,
  Sha384,
  Sha512,
}

impl HashKind {
  fn parse(name: &str) -> Option<Self> {
    match name.to_ascii_uppercase().as_str() {
      "SHA-256" => Some(HashKind::Sha256),
      "SHA-384" => Some(HashKind::Sha384),
      "SHA-512" => Some(HashKind::Sha512),
      _ => None,
    }
  }

  fn name(self) -> &'static str {
    match self {
      HashKind::Sha256 => "SHA-256",
      HashKind::Sha384 => "SHA-384",
      HashKind::Sha512 => "SHA-512",
    }
  }

  fn jwk_name(self) -> &'static str {
    match self {
      HashKind::Sha256 => "HS256",
      HashKind::Sha384 => "HS384",
      HashKind::Sha512 => "HS512",
    }
  }

  fn block(self) -> usize {
    match self {
      HashKind::Sha256 => 64,
      _ => 128,
    }
  }

  fn digest(self, data: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    match self {
      HashKind::Sha256 => sha2::Sha256::digest(data).to_vec(),
      HashKind::Sha384 => sha2::Sha384::digest(data).to_vec(),
      HashKind::Sha512 => sha2::Sha512::digest(data).to_vec(),
    }
  }
}

fn hmac(hash: HashKind, key: &[u8], data: &[u8]) -> Vec<u8> {
  let block = hash.block();
  let mut key = if key.len() > block { hash.digest(key) } else { key.to_vec() };
  key.resize(block, 0);
  let mut inner: Vec<u8> = key.iter().map(|byte| byte ^ 0x36).collect();
  inner.extend_from_slice(data);
  let mut outer: Vec<u8> = key.iter().map(|byte| byte ^ 0x5c).collect();
  outer.extend(hash.digest(&inner));
  hash.digest(&outer)
}

fn pbkdf2(hash: HashKind, password: &[u8], salt: &[u8], iterations: u32, length: usize) -> Vec<u8> {
  let mut out = Vec::with_capacity(length);
  let mut block_index: u32 = 1;
  while out.len() < length {
    let mut message = salt.to_vec();
    message.extend_from_slice(&block_index.to_be_bytes());
    let mut current = hmac(hash, password, &message);
    let mut block = current.clone();
    for _ in 1..iterations {
      current = hmac(hash, password, &current);
      for (target, byte) in block.iter_mut().zip(&current) {
        *target ^= byte;
      }
    }
    out.extend(block);
    block_index += 1;
  }
  out.truncate(length);
  out
}

fn hkdf(hash: HashKind, secret: &[u8], salt: &[u8], info: &[u8], length: usize) -> Vec<u8> {
  let salt = if salt.is_empty() { vec![0u8; hash.digest(&[]).len()] } else { salt.to_vec() };
  let pseudo_random = hmac(hash, &salt, secret);
  let mut out = Vec::with_capacity(length);
  let mut previous: Vec<u8> = Vec::new();
  let mut counter: u8 = 1;
  while out.len() < length {
    let mut message = previous.clone();
    message.extend_from_slice(info);
    message.push(counter);
    previous = hmac(hash, &pseudo_random, &message);
    out.extend_from_slice(&previous);
    counter = counter.wrapping_add(1);
  }
  out.truncate(length);
  out
}

#[derive(Clone, Copy, PartialEq)]
enum KeyAlgorithm {
  Hmac(HashKind, u32),
  Pbkdf2,
  Hkdf,
}

struct CryptoKeyData {
  algorithm: KeyAlgorithm,
  secret: Vec<u8>,
  extractable: bool,
  usages: Vec<String>,
  algorithm_object: Option<v8::Global<v8::Value>>,
  usages_object: Option<v8::Global<v8::Value>>,
}

const USAGE_ORDER: [&str; 8] = ["encrypt", "decrypt", "sign", "verify", "deriveKey", "deriveBits", "wrapKey", "unwrapKey"];
const UNRECOGNIZED: &str = "Algorithm: Unrecognized name";

fn algorithm_name<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> String {
  let name = if value.is_string() { value.to_rust_string_lossy(scope) } else { field_string(scope, value, "name").unwrap_or_default() };
  match name.to_ascii_uppercase().as_str() {
    "HMAC" => "HMAC".into(),
    "PBKDF2" => "PBKDF2".into(),
    "HKDF" => "HKDF".into(),
    _ => name,
  }
}

fn hash_parameter<'s>(scope: &mut v8::PinScope<'s, '_>, algorithm: v8::Local<'s, v8::Value>) -> Option<HashKind> {
  let hash = field(scope, algorithm, "hash")?;
  let name = algorithm_name(scope, hash);
  HashKind::parse(&name)
}

fn usage_list<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Vec<String> {
  let mut usages: Vec<String> = Vec::new();
  for usage in strings_of(scope, value).unwrap_or_default() {
    if !usages.contains(&usage) {
      usages.push(usage);
    }
  }
  usages.sort_by_key(|usage| USAGE_ORDER.iter().position(|known| known == usage).unwrap_or(USAGE_ORDER.len()));
  usages
}

fn allowed_usages(algorithm: KeyAlgorithm) -> &'static [&'static str] {
  match algorithm {
    KeyAlgorithm::Hmac(..) => &["sign", "verify"],
    _ => &["deriveKey", "deriveBits"],
  }
}

fn create_key<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, algorithm: KeyAlgorithm, secret: Vec<u8>, extractable: bool, usages: Vec<String>) -> Result<v8::Local<'s, v8::Object>, (&'static str, &'static str)> {
  let allowed = allowed_usages(algorithm);
  if usages.iter().any(|usage| !allowed.contains(&usage.as_str())) {
    return Err(("SyntaxError", "Cannot create a key using the specified key usages."));
  }
  if usages.is_empty() && matches!(algorithm, KeyAlgorithm::Hmac(..)) {
    return Err(("SyntaxError", "Usages cannot be empty when creating a key."));
  }
  Ok(host::wrap_new(scope, Backing::Data(Box::new(CryptoKeyData { algorithm, secret, extractable, usages, algorithm_object: None, usages_object: None })), realm, "CryptoKey"))
}

fn base64url_encode(bytes: &[u8]) -> String {
  crate::impls::window::base64_encode(bytes).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string()
}

fn base64url_decode(text: &str) -> Option<Vec<u8>> {
  let mut standard = text.replace('-', "+").replace('_', "/");
  while standard.len() % 4 != 0 {
    standard.push('=');
  }
  crate::impls::window::base64_decode(&standard)
}

fn key_of<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Option<(ObjId, KeyAlgorithm, Vec<u8>, bool, Vec<String>)> {
  let object = value.to_object(scope).filter(|_| value.is_object())?;
  let id = host::obj_id(scope, object)?;
  host::data_ref::<CryptoKeyData, _>(id, |key| (id, key.algorithm, key.secret.clone(), key.extractable, key.usages.clone()))
}

fn subtle_arguments(args: &v8::FunctionCallbackArguments, method: &str, required: i32) -> Option<String> {
  let count = args.length();
  if count < required {
    return Some(format!("Failed to execute '{method}' on 'SubtleCrypto': {required} argument{} required, but only {count} present.", if required == 1 { "" } else { "s" }));
  }
  None
}

h!(subtle_import_key(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "importKey", 5) {
    return reject_type(scope, rv, &message);
  }
  let format = arg_string(scope, args, 0)?;
  let algorithm = args.get(2);
  let name = algorithm_name(scope, algorithm);
  let extractable = arg_bool(scope, args, 3);
  let usages = usage_list(scope, args.get(4));
  let secret = match format.as_str() {
    "raw" => buffer_source(args.get(1)),
    "jwk" => {
      let kty = field_string(scope, args.get(1), "kty").unwrap_or_default();
      if kty != "oct" {
        return reject_dom(scope, rv, "DataError", "The JWK \"kty\" member was not \"oct\"");
      }
      field_string(scope, args.get(1), "k").and_then(|k| base64url_decode(&k))
    }
    "pkcs8" | "spki" => return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED),
    other => return reject_type(scope, rv, &format!("Failed to execute 'importKey' on 'SubtleCrypto': The provided value '{other}' is not a valid enum value of type KeyFormat.")),
  };
  let Some(secret) = secret else {
    return reject_dom(scope, rv, "DataError", "The key data is not valid.");
  };
  let key_algorithm = match name.as_str() {
    "HMAC" => {
      let Some(hash) = hash_parameter(scope, algorithm) else {
        return reject_type(scope, rv, "HmacImportParams: hash: Missing or not an AlgorithmIdentifier");
      };
      let length = field_f64(scope, algorithm, "length").map(|length| length as u32).unwrap_or((secret.len() * 8) as u32);
      KeyAlgorithm::Hmac(hash, length)
    }
    "PBKDF2" | "HKDF" => {
      if format != "raw" {
        return reject_dom(scope, rv, "NotSupportedError", "Unsupported import key format for algorithm");
      }
      if extractable {
        return reject_dom(scope, rv, "SyntaxError", "extractable must be false");
      }
      if name == "PBKDF2" { KeyAlgorithm::Pbkdf2 } else { KeyAlgorithm::Hkdf }
    }
    _ => return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED),
  };
  let realm = receiver_realm(scope, args);
  match create_key(scope, realm, key_algorithm, secret, extractable, usages) {
    Ok(key) => resolve_with(scope, rv, key.into()),
    Err((name, message)) => reject_dom(scope, rv, name, message),
  }
});

h!(subtle_generate_key(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "generateKey", 3) {
    return reject_type(scope, rv, &message);
  }
  let algorithm = args.get(0);
  let name = algorithm_name(scope, algorithm);
  if name != "HMAC" {
    return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED);
  }
  let Some(hash) = hash_parameter(scope, algorithm) else {
    return reject_type(scope, rv, "HmacKeyGenParams: hash: Missing or not an AlgorithmIdentifier");
  };
  let length = field_f64(scope, algorithm, "length").map(|length| length as u32).unwrap_or((hash.block() * 8) as u32);
  let mut secret = vec![0u8; length.div_ceil(8) as usize];
  crate::impls::misc::random_bytes(&mut secret);
  let extractable = arg_bool(scope, args, 1);
  let usages = usage_list(scope, args.get(2));
  let realm = receiver_realm(scope, args);
  match create_key(scope, realm, KeyAlgorithm::Hmac(hash, length), secret, extractable, usages) {
    Ok(key) => resolve_with(scope, rv, key.into()),
    Err((name, message)) => reject_dom(scope, rv, name, message),
  }
});

h!(subtle_export_key(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "exportKey", 2) {
    return reject_type(scope, rv, &message);
  }
  let format = arg_string(scope, args, 0)?;
  let Some((_, algorithm, secret, extractable, usages)) = key_of(scope, args.get(1)) else {
    return reject_type(scope, rv, "Failed to execute 'exportKey' on 'SubtleCrypto': parameter 2 is not of type 'CryptoKey'.");
  };
  if !extractable {
    return reject_dom(scope, rv, "InvalidAccessError", "key is not extractable");
  }
  let KeyAlgorithm::Hmac(hash, _) = algorithm else {
    return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED);
  };
  match format.as_str() {
    "raw" => {
      let buffer = crate::impls::frames::new_array_buffer(scope, &secret);
      resolve_with(scope, rv, buffer.into())
    }
    "jwk" => {
      let alg = string(scope, hash.jwk_name());
      let ext = boolean(scope, true);
      let k = string(scope, &base64url_encode(&secret));
      let key_ops = string_array(scope, &usages).into();
      let kty = string(scope, "oct");
      let value = object_with(scope, &[("alg", alg), ("ext", ext), ("k", k), ("key_ops", key_ops), ("kty", kty)]);
      resolve_with(scope, rv, value.into())
    }
    _ => reject_dom(scope, rv, "NotSupportedError", "Unsupported export key format for algorithm"),
  }
});

fn usable_key<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, index: i32, usage: &str, method: &str) -> Result<(KeyAlgorithm, Vec<u8>), (bool, String)> {
  let Some((_, algorithm, secret, _, usages)) = key_of(scope, args.get(index)) else {
    return Err((true, format!("Failed to execute '{method}' on 'SubtleCrypto': parameter {} is not of type 'CryptoKey'.", index + 1)));
  };
  if !usages.iter().any(|known| known == usage) {
    return Err((false, "key.usages does not permit this operation".into()));
  }
  Ok((algorithm, secret))
}

fn reject_key<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>, error: (bool, String)) -> Res {
  if error.0 { reject_type(scope, rv, &error.1) } else { reject_dom(scope, rv, "InvalidAccessError", &error.1) }
}

h!(subtle_sign(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "sign", 3) {
    return reject_type(scope, rv, &message);
  }
  let name = algorithm_name(scope, args.get(0));
  if name != "HMAC" {
    return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED);
  }
  let (algorithm, secret) = match usable_key(scope, args, 1, "sign", "sign") {
    Ok(key) => key,
    Err(error) => return reject_key(scope, rv, error),
  };
  let KeyAlgorithm::Hmac(hash, _) = algorithm else {
    return reject_dom(scope, rv, "InvalidAccessError", "key.algorithm does not match that of operation");
  };
  let data = buffer_source(args.get(2)).unwrap_or_default();
  let signature = hmac(hash, &secret, &data);
  let buffer = crate::impls::frames::new_array_buffer(scope, &signature);
  resolve_with(scope, rv, buffer.into())
});

h!(subtle_verify(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "verify", 4) {
    return reject_type(scope, rv, &message);
  }
  let name = algorithm_name(scope, args.get(0));
  if name != "HMAC" {
    return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED);
  }
  let (algorithm, secret) = match usable_key(scope, args, 1, "verify", "verify") {
    Ok(key) => key,
    Err(error) => return reject_key(scope, rv, error),
  };
  let KeyAlgorithm::Hmac(hash, _) = algorithm else {
    return reject_dom(scope, rv, "InvalidAccessError", "key.algorithm does not match that of operation");
  };
  let signature = buffer_source(args.get(2)).unwrap_or_default();
  let data = buffer_source(args.get(3)).unwrap_or_default();
  let value = boolean(scope, hmac(hash, &secret, &data) == signature);
  resolve_with(scope, rv, value)
});

fn derive<'s>(scope: &mut v8::PinScope<'s, '_>, algorithm: v8::Local<'s, v8::Value>, key: KeyAlgorithm, secret: &[u8], length_bits: u32) -> Result<Vec<u8>, (&'static str, String)> {
  let name = algorithm_name(scope, algorithm);
  let matches = matches!((name.as_str(), key), ("PBKDF2", KeyAlgorithm::Pbkdf2) | ("HKDF", KeyAlgorithm::Hkdf));
  if !matches {
    if name != "PBKDF2" && name != "HKDF" {
      return Err(("NotSupportedError", UNRECOGNIZED.into()));
    }
    return Err(("InvalidAccessError", "key.algorithm does not match that of operation".into()));
  }
  if length_bits % 8 != 0 {
    return Err(("OperationError", "length must be a multiple of 8 bits".into()));
  }
  let Some(hash) = hash_parameter(scope, algorithm) else {
    return Err(("TypeError", format!("{}: hash: Missing or not an AlgorithmIdentifier", if name == "PBKDF2" { "Pbkdf2Params" } else { "HkdfParams" })));
  };
  let salt = field(scope, algorithm, "salt").and_then(buffer_source).unwrap_or_default();
  let length = (length_bits / 8) as usize;
  if name == "PBKDF2" {
    let iterations = field_f64(scope, algorithm, "iterations").unwrap_or(0.0);
    if iterations < 1.0 {
      return Err(("OperationError", "iterations must not be zero".into()));
    }
    Ok(pbkdf2(hash, secret, &salt, iterations as u32, length))
  } else {
    let info = field(scope, algorithm, "info").and_then(buffer_source).unwrap_or_default();
    Ok(hkdf(hash, secret, &salt, &info, length))
  }
}

fn reject_derive<'s>(scope: &mut v8::PinScope<'s, '_>, rv: &mut v8::ReturnValue<'s, v8::Value>, error: (&'static str, String)) -> Res {
  if error.0 == "TypeError" { reject_type(scope, rv, &error.1) } else { reject_dom(scope, rv, error.0, &error.1) }
}

h!(subtle_derive_bits(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "deriveBits", 2) {
    return reject_type(scope, rv, &message);
  }
  let (key, secret) = match usable_key(scope, args, 1, "deriveBits", "deriveBits") {
    Ok(key) => key,
    Err(error) => return reject_key(scope, rv, error),
  };
  let length = args.get(2);
  if length.is_null_or_undefined() {
    return reject_dom(scope, rv, "OperationError", "length cannot be null");
  }
  let length = length.uint32_value(scope).unwrap_or(0);
  match derive(scope, args.get(0), key, &secret, length) {
    Ok(bytes) => {
      let buffer = crate::impls::frames::new_array_buffer(scope, &bytes);
      resolve_with(scope, rv, buffer.into())
    }
    Err(error) => reject_derive(scope, rv, error),
  }
});

h!(subtle_derive_key(scope, args, rv) {
  if let Some(message) = subtle_arguments(args, "deriveKey", 5) {
    return reject_type(scope, rv, &message);
  }
  let (key, secret) = match usable_key(scope, args, 1, "deriveKey", "deriveKey") {
    Ok(key) => key,
    Err(error) => return reject_key(scope, rv, error),
  };
  let derived_type = args.get(2);
  if algorithm_name(scope, derived_type) != "HMAC" {
    return reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED);
  }
  let Some(hash) = hash_parameter(scope, derived_type) else {
    return reject_type(scope, rv, "HmacImportParams: hash: Missing or not an AlgorithmIdentifier");
  };
  let length = field_f64(scope, derived_type, "length").map(|length| length as u32).unwrap_or((hash.block() * 8) as u32);
  let bytes = match derive(scope, args.get(0), key, &secret, length.div_ceil(8) * 8) {
    Ok(bytes) => bytes,
    Err(error) => return reject_derive(scope, rv, error),
  };
  let extractable = arg_bool(scope, args, 3);
  let usages = usage_list(scope, args.get(4));
  let realm = receiver_realm(scope, args);
  match create_key(scope, realm, KeyAlgorithm::Hmac(hash, length), bytes, extractable, usages) {
    Ok(key) => resolve_with(scope, rv, key.into()),
    Err((name, message)) => reject_dom(scope, rv, name, message),
  }
});

h!(subtle_unsupported(scope, args, rv) {
  reject_dom(scope, rv, "NotSupportedError", UNRECOGNIZED)
});

h!(key_type(scope, args, rv) {
  host::this_data::<CryptoKeyData, _>(scope, args, |_| ())?;
  set_str(scope, rv, "secret")
});

h!(key_extractable(scope, args, rv) {
  let extractable = host::this_data::<CryptoKeyData, _>(scope, args, |key| key.extractable)?;
  rv.set_bool(extractable);
  Ok(())
});

h!(key_algorithm(scope, args, rv) {
  let (cached, algorithm) = host::this_data::<CryptoKeyData, _>(scope, args, |key| (key.algorithm_object.clone(), key.algorithm))?;
  if let Some(cached) = cached {
    rv.set(v8::Local::new(scope, &cached));
    return Ok(());
  }
  let value: v8::Local<v8::Value> = match algorithm {
    KeyAlgorithm::Hmac(hash, length) => {
      let name = string(scope, "HMAC");
      let hash_name = string(scope, hash.name());
      let hash_object = object_with(scope, &[("name", hash_name)]).into();
      let length = number(scope, length as f64);
      object_with(scope, &[("name", name), ("hash", hash_object), ("length", length)]).into()
    }
    KeyAlgorithm::Pbkdf2 | KeyAlgorithm::Hkdf => {
      let name = string(scope, if algorithm == KeyAlgorithm::Pbkdf2 { "PBKDF2" } else { "HKDF" });
      object_with(scope, &[("name", name)]).into()
    }
  };
  let global = v8::Global::new(scope, value);
  host::this_data::<CryptoKeyData, _>(scope, args, |key| key.algorithm_object = Some(global))?;
  rv.set(value);
  Ok(())
});

h!(key_usages(scope, args, rv) {
  let (cached, usages) = host::this_data::<CryptoKeyData, _>(scope, args, |key| (key.usages_object.clone(), key.usages.clone()))?;
  if let Some(cached) = cached {
    rv.set(v8::Local::new(scope, &cached));
    return Ok(());
  }
  let value: v8::Local<v8::Value> = string_array(scope, &usages).into();
  let global = v8::Global::new(scope, value);
  host::this_data::<CryptoKeyData, _>(scope, args, |key| key.usages_object = Some(global))?;
  rv.set(value);
  Ok(())
});

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  vec![
    ("MediaCapabilities", "decodingInfo", Method, decoding_info),
    ("MediaCapabilities", "encodingInfo", Method, encoding_info),
    ("MediaDevices", "enumerateDevices", Method, enumerate_devices),
    ("MediaDevices", "getSupportedConstraints", Method, supported_constraints),
    ("MediaDevices", "getUserMedia", Method, capture_denied),
    ("MediaDevices", "getDisplayMedia", Method, capture_denied),
    ("MediaSource", "constructor", Construct, media_source_constructor),
    ("MediaSource", "isTypeSupported", StaticMethod, media_source_is_type_supported),
    ("MediaSource", "canConstructInDedicatedWorker", StaticGet, true_getter),
    ("Permissions", "query", Method, permissions_query),
    ("PermissionStatus", "name", Get, permission_name),
    ("PermissionStatus", "state", Get, permission_state_getter),
    ("Navigator", "plugins", Get, navigator_plugins),
    ("Navigator", "mimeTypes", Get, navigator_mime_types),
    ("PluginArray", "length", Get, collection_length),
    ("PluginArray", "item", Method, collection_item),
    ("PluginArray", "namedItem", Method, collection_named_item),
    ("PluginArray", "refresh", Method, undefined_method),
    ("MimeTypeArray", "length", Get, collection_length),
    ("MimeTypeArray", "item", Method, collection_item),
    ("MimeTypeArray", "namedItem", Method, collection_named_item),
    ("Plugin", "length", Get, collection_length),
    ("Plugin", "item", Method, collection_item),
    ("Plugin", "namedItem", Method, collection_named_item),
    ("Plugin", "name", Get, plugin_field),
    ("Plugin", "filename", Get, plugin_field),
    ("Plugin", "description", Get, plugin_field),
    ("MimeType", "type", Get, mime_type_field),
    ("MimeType", "suffixes", Get, mime_type_field),
    ("MimeType", "description", Get, mime_type_field),
    ("MimeType", "enabledPlugin", Get, mime_type_plugin),
    ("Navigator", "getBattery", Method, get_battery),
    ("BatteryManager", "charging", Get, battery_value),
    ("BatteryManager", "chargingTime", Get, battery_value),
    ("BatteryManager", "dischargingTime", Get, battery_value),
    ("BatteryManager", "level", Get, battery_value),
    ("Navigator", "getGamepads", Method, get_gamepads),
    ("Navigator", "storageBuckets", Get, storage_buckets),
    ("Keyboard", "getLayoutMap", Method, get_layout_map),
    ("Keyboard", "lock", Method, keyboard_lock),
    ("Keyboard", "unlock", Method, speech_noop),
    ("KeyboardLayoutMap", "size", Get, layout_size),
    ("KeyboardLayoutMap", "get", Method, layout_get),
    ("KeyboardLayoutMap", "has", Method, layout_has),
    ("KeyboardLayoutMap", "entries", Method, layout_iterate),
    ("KeyboardLayoutMap", "keys", Method, layout_iterate),
    ("KeyboardLayoutMap", "values", Method, layout_iterate),
    ("KeyboardLayoutMap", "forEach", Method, layout_for_each),
    ("NetworkInformation", "downlink", Get, connection_value),
    ("NetworkInformation", "effectiveType", Get, connection_value),
    ("NetworkInformation", "rtt", Get, connection_value),
    ("NetworkInformation", "saveData", Get, connection_value),
    ("NetworkInformation", "type", Get, connection_value),
    ("NetworkInformation", "downlinkMax", Get, connection_value),
    ("Notification", "constructor", Construct, notification_constructor),
    ("Notification", "permission", StaticGet, notification_permission),
    ("Notification", "maxActions", StaticGet, notification_max_actions),
    ("Notification", "requestPermission", StaticMethod, notification_request_permission),
    ("Notification", "title", Get, notification_string),
    ("Notification", "dir", Get, notification_string),
    ("Notification", "lang", Get, notification_string),
    ("Notification", "body", Get, notification_string),
    ("Notification", "tag", Get, notification_string),
    ("Notification", "icon", Get, notification_string),
    ("Notification", "badge", Get, notification_string),
    ("Notification", "image", Get, notification_string),
    ("Notification", "timestamp", Get, notification_timestamp),
    ("Notification", "renotify", Get, notification_flag),
    ("Notification", "requireInteraction", Get, notification_flag),
    ("Notification", "silent", Get, notification_null),
    ("Notification", "data", Get, notification_null),
    ("Notification", "vibrate", Get, notification_list),
    ("Notification", "actions", Get, notification_list),
    ("Notification", "close", Method, undefined_method),
    ("SpeechSynthesis", "getVoices", Method, get_voices),
    ("SpeechSynthesisVoice", "voiceURI", Get, voice_field),
    ("SpeechSynthesisVoice", "name", Get, voice_field),
    ("SpeechSynthesisVoice", "lang", Get, voice_field),
    ("SpeechSynthesisVoice", "localService", Get, voice_field),
    ("SpeechSynthesisVoice", "default", Get, voice_field),
    ("MediaDeviceInfo", "deviceId", Get, device_field),
    ("MediaDeviceInfo", "kind", Get, device_field),
    ("MediaDeviceInfo", "label", Get, device_field),
    ("MediaDeviceInfo", "groupId", Get, device_field),
    ("MediaDeviceInfo", "toJSON", Method, device_to_json),
    ("SpeechSynthesis", "pending", Get, speech_flag),
    ("SpeechSynthesis", "speaking", Get, speech_flag),
    ("SpeechSynthesis", "paused", Get, speech_flag),
    ("SpeechSynthesis", "cancel", Method, speech_noop),
    ("SpeechSynthesis", "pause", Method, speech_noop),
    ("SpeechSynthesis", "resume", Method, speech_noop),
    ("SpeechSynthesis", "speak", Method, speech_noop),
    ("Summarizer", "availability", StaticMethod, summarizer_availability),
    ("Summarizer", "create", StaticMethod, summarizer_create),
    ("StorageManager", "estimate", Method, storage_estimate),
    ("StorageManager", "persisted", Method, storage_persisted),
    ("StorageManager", "persist", Method, storage_persisted),
    ("StorageManager", "getDirectory", Method, storage_get_directory),
    ("FileSystemHandle", "kind", Get, handle_kind),
    ("FileSystemHandle", "name", Get, handle_name),
    ("FileSystemHandle", "isSameEntry", Method, handle_is_same_entry),
    ("FileSystemDirectoryHandle", "getFileHandle", Method, directory_get_file_handle),
    ("FileSystemDirectoryHandle", "getDirectoryHandle", Method, directory_get_directory_handle),
    ("FileSystemDirectoryHandle", "removeEntry", Method, directory_remove_entry),
    ("FileSystemFileHandle", "getFile", Method, file_get_file),
    ("FileSystemFileHandle", "createSyncAccessHandle", Method, file_create_sync_access_handle),
    ("FileSystemSyncAccessHandle", "read", Method, sync_read),
    ("FileSystemSyncAccessHandle", "write", Method, sync_write),
    ("FileSystemSyncAccessHandle", "truncate", Method, sync_truncate),
    ("FileSystemSyncAccessHandle", "getSize", Method, sync_get_size),
    ("FileSystemSyncAccessHandle", "flush", Method, sync_flush),
    ("FileSystemSyncAccessHandle", "close", Method, sync_close),
    ("FileSystemSyncAccessHandle", "mode", Get, sync_mode),
    ("SubtleCrypto", "importKey", Method, subtle_import_key),
    ("SubtleCrypto", "exportKey", Method, subtle_export_key),
    ("SubtleCrypto", "generateKey", Method, subtle_generate_key),
    ("SubtleCrypto", "sign", Method, subtle_sign),
    ("SubtleCrypto", "verify", Method, subtle_verify),
    ("SubtleCrypto", "deriveBits", Method, subtle_derive_bits),
    ("SubtleCrypto", "deriveKey", Method, subtle_derive_key),
    ("SubtleCrypto", "encrypt", Method, subtle_unsupported),
    ("SubtleCrypto", "decrypt", Method, subtle_unsupported),
    ("SubtleCrypto", "wrapKey", Method, subtle_unsupported),
    ("SubtleCrypto", "unwrapKey", Method, subtle_unsupported),
    ("CryptoKey", "type", Get, key_type),
    ("CryptoKey", "extractable", Get, key_extractable),
    ("CryptoKey", "algorithm", Get, key_algorithm),
    ("CryptoKey", "usages", Get, key_usages),
  ]
}
