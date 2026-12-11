use super::util::*;
use crate::bindings::{v8_str, Kind, Throw};
use crate::dom::{NodeId, ObjId, RealmId};
use crate::h;
use crate::host::{self, dom, with, Backing};
use crate::impls::Entry;
use std::cell::RefCell;
use std::collections::HashMap;

pub struct StorageData {
  pub kind: &'static str,
  pub realm: RealmId,
}

pub struct SearchParams {
  pub pairs: Vec<(String, String)>,
}

pub struct StringList(pub Vec<String>);

pub struct BlobData {
  pub bytes: Vec<u8>,
  pub kind: String,
}

pub struct MediaQueryData {
  pub query: String,
  pub matches: bool,
}

#[allow(dead_code)]
pub struct TraversalData {
  pub root: NodeId,
  pub current: NodeId,
  pub what_to_show: u32,
  pub filter: Option<v8::Global<v8::Value>>,
  pub before_reference: bool,
  pub walker: bool,
}

thread_local! {
  static BLOBS: RefCell<HashMap<String, (Vec<u8>, String)>> = RefCell::new(HashMap::new());
  static STORAGE: RefCell<HashMap<(String, &'static str), Vec<(String, String)>>> = RefCell::new(HashMap::new());
  static RANDOM_STATE: RefCell<u64> = RefCell::new(0x9e3779b97f4a7c15 ^ (host::now_epoch_ms() as u64));
}

pub fn timezone_offset_minutes() -> i64 {
  0
}

pub fn string_list<'s>(scope: &mut v8::PinScope<'s, '_>, items: Vec<String>) -> v8::Local<'s, v8::Object> {
  let realm = host::realm_of_context(scope);
  host::wrap_new(scope, Backing::Data(Box::new(StringList(items))), realm, "DOMStringList")
}

pub fn indexed<'s>(scope: &mut v8::PinScope<'s, '_>, id: ObjId, index: u32) -> Option<Option<v8::Local<'s, v8::Value>>> {
  if let Some(item) = host::data_ref::<StringList, _>(id, |list| list.0.get(index as usize).cloned()) {
    return Some(item.map(|item| v8_str(scope, &item).into()));
  }
  if host::data_ref::<StorageData, _>(id, |_| ()).is_some() {
    return Some(None);
  }
  let kind = with(|host| match &host.objects[id as usize].backing {
    Backing::Plain => Some(()),
    _ => None,
  });
  if kind.is_some() {
    return Some(None);
  }
  None
}

pub fn length(id: ObjId) -> Option<u32> {
  if let Some(length) = host::data_ref::<StringList, _>(id, |list| list.0.len() as u32) {
    return Some(length);
  }
  if with(|host| matches!(host.objects[id as usize].backing, Backing::Plain)) {
    return Some(0);
  }
  None
}

h!(string_list_length(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  rv.set_uint32(length(id).unwrap_or(0));
  Ok(())
});

h!(string_list_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let index = arg_u32(scope, args, 0)?;
  match host::data_ref::<StringList, _>(id, |list| list.0.get(index as usize).cloned()).flatten() {
    Some(item) => set_str(scope, rv, &item),
    None => {
      rv.set_null();
      Ok(())
    }
  }
});

h!(string_list_contains(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let value = arg_string(scope, args, 0)?;
  rv.set_bool(host::data_ref::<StringList, _>(id, |list| list.0.contains(&value)).unwrap_or(false));
  Ok(())
});

fn storage_key(id: ObjId) -> Option<(String, &'static str)> {
  let (realm, kind) = host::data_ref::<StorageData, _>(id, |data| (data.realm, data.kind))?;
  let origin = with(|host| host.realms[realm as usize].origin.clone());
  Some((origin, kind))
}

fn storage<R>(id: ObjId, f: impl FnOnce(&mut Vec<(String, String)>) -> R) -> Option<R> {
  let key = storage_key(id)?;
  Some(STORAGE.with(|storage| f(storage.borrow_mut().entry(key).or_default())))
}

h!(storage_get_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  need(args, 1, "getItem", "Storage")?;
  let key = arg_string(scope, args, 0)?;
  let value = storage(id, |items| items.iter().find(|(name, _)| *name == key).map(|(_, value)| value.clone())).flatten();
  set_opt_str(scope, rv, value.as_deref())
});

h!(storage_set_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  need(args, 2, "setItem", "Storage")?;
  let key = arg_string(scope, args, 0)?;
  let value = arg_string(scope, args, 1)?;
  storage(id, |items| match items.iter_mut().find(|(name, _)| *name == key) {
    Some(entry) => entry.1 = value,
    None => items.push((key, value)),
  });
  Ok(())
});

h!(storage_remove_item(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  need(args, 1, "removeItem", "Storage")?;
  let key = arg_string(scope, args, 0)?;
  storage(id, |items| items.retain(|(name, _)| *name != key));
  Ok(())
});

h!(storage_clear(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  storage(id, |items| items.clear());
  Ok(())
});

h!(storage_key_method(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let index = arg_u32(scope, args, 0)?;
  let key = storage(id, |items| items.get(index as usize).map(|(name, _)| name.clone())).flatten();
  set_opt_str(scope, rv, key.as_deref())
});

h!(storage_length(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  rv.set_uint32(storage(id, |items| items.len() as u32).unwrap_or(0));
  Ok(())
});

pub fn storage_named_get<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, key: v8::Local<'s, v8::Name>, args: v8::PropertyCallbackArguments<'s>, mut rv: v8::ReturnValue<v8::Value>) -> v8::Intercepted {
  if key.is_symbol() {
    return v8::Intercepted::kNo;
  }
  let Some(id) = host::obj_id(scope, args.holder()) else { return v8::Intercepted::kNo };
  let name = key.to_rust_string_lossy(scope);
  let value = storage(id, |items| items.iter().find(|(item, _)| *item == name).map(|(_, value)| value.clone())).flatten();
  match value {
    Some(value) => {
      rv.set(v8_str(scope, &value).into());
      v8::Intercepted::kYes
    }
    None => v8::Intercepted::kNo,
  }
}

pub fn storage_named_set<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, key: v8::Local<'s, v8::Name>, value: v8::Local<'s, v8::Value>, args: v8::PropertyCallbackArguments<'s>, _rv: v8::ReturnValue<v8::Boolean>) -> v8::Intercepted {
  if key.is_symbol() {
    return v8::Intercepted::kNo;
  }
  let Some(id) = host::obj_id(scope, args.holder()) else { return v8::Intercepted::kNo };
  let name = key.to_rust_string_lossy(scope);
  let value = value.to_rust_string_lossy(scope);
  storage(id, |items| match items.iter_mut().find(|(item, _)| *item == name) {
    Some(entry) => entry.1 = value,
    None => items.push((name, value)),
  });
  v8::Intercepted::kYes
}

pub fn document_cookie(realm: RealmId) -> String {
  with(|host| host.realms[realm as usize].cookies.iter().map(|(name, value)| if name.is_empty() { value.clone() } else { format!("{name}={value}") }).collect::<Vec<_>>().join("; "))
}

pub fn set_document_cookie(realm: RealmId, text: &str) {
  let pair = text.split(';').next().unwrap_or("").trim();
  let (name, value) = match pair.split_once('=') {
    Some((name, value)) => (name.trim().to_string(), value.trim().to_string()),
    None => (String::new(), pair.to_string()),
  };
  let expired = text.to_ascii_lowercase().contains("max-age=0") || text.to_ascii_lowercase().contains("max-age=-") || text.contains("01 Jan 1970");
  with(|host| {
    let cookies = &mut host.realms[realm as usize].cookies;
    cookies.retain(|(existing, _)| *existing != name);
    if !expired {
      cookies.push((name.clone(), value.clone()));
    }
  });
  crate::impls::trace::cookie_set(realm, &name, &value);
}

pub fn media_query_list<'s>(scope: &mut v8::PinScope<'s, '_>, query: &str) -> v8::Local<'s, v8::Object> {
  let realm = host::realm_of_context(scope);
  let matches = crate::impls::css::media_matches(query);
  host::wrap_new(scope, Backing::Data(Box::new(MediaQueryData { query: query.to_string(), matches })), realm, "MediaQueryList")
}

h!(media_matches(scope, args, rv) {
  let matches = host::this_data::<MediaQueryData, _>(scope, args, |data| data.matches)?;
  rv.set_bool(matches);
  Ok(())
});

h!(media_text(scope, args, rv) {
  let query = host::this_data::<MediaQueryData, _>(scope, args, |data| data.query.clone())?;
  set_str(scope, rv, &crate::impls::css::normalize_media(&query))
});

h!(noop(scope, args, rv) {
  Ok(())
});

pub fn idle_deadline<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Value> {
  let realm = host::realm_of_context(scope);
  let start = crate::impls::performance::now(realm);
  host::wrap_new(scope, Backing::Data(Box::new(start)), realm, "IdleDeadline").into()
}

h!(idle_time_remaining(scope, args, rv) {
  let realm = host::realm_of_context(scope);
  let start = host::this_data::<f64, _>(scope, args, |start| *start)?;
  let remaining = (50.0 - (crate::impls::performance::now(realm) - start)).max(0.0);
  rv.set_double(remaining);
  Ok(())
});

h!(idle_did_timeout(scope, args, rv) {
  rv.set_bool(false);
  Ok(())
});

pub fn register_blob_url<'s>(scope: &mut v8::PinScope<'s, '_>, realm: RealmId, value: v8::Local<'s, v8::Value>) -> Result<String, Throw> {
  let object = value.to_object(scope).filter(|_| value.is_object()).ok_or_else(|| Throw::Type("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.".into()))?;
  let id = host::obj_id(scope, object).ok_or_else(|| Throw::Type("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.".into()))?;
  let (bytes, kind) = host::data_ref::<BlobData, _>(id, |blob| (blob.bytes.clone(), blob.kind.clone())).ok_or_else(|| Throw::Type("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.".into()))?;
  let origin = with(|host| host.realms[realm as usize].origin.clone());
  let url = format!("blob:{origin}/{}", random_uuid());
  BLOBS.with(|blobs| blobs.borrow_mut().insert(url.clone(), (bytes, kind)));
  Ok(url)
}

pub fn revoke_blob_url(url: &str) {
  BLOBS.with(|blobs| blobs.borrow_mut().remove(url));
}

pub fn blob_url_content(url: &str) -> Option<(Vec<u8>, String)> {
  BLOBS.with(|blobs| blobs.borrow().get(url).cloned())
}

pub fn random_bytes(buffer: &mut [u8]) {
  let mut seed = [0u8; 8];
  if getrandom_fill(&mut seed) {
    RANDOM_STATE.with(|state| *state.borrow_mut() ^= u64::from_le_bytes(seed));
  }
  if getrandom_fill(buffer) {
    return;
  }
  RANDOM_STATE.with(|state| {
    let mut state = state.borrow_mut();
    for byte in buffer.iter_mut() {
      *state ^= *state << 13;
      *state ^= *state >> 7;
      *state ^= *state << 17;
      *byte = (*state >> 24) as u8;
    }
  });
}

fn getrandom_fill(buffer: &mut [u8]) -> bool {
  use std::io::Read;
  std::fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(buffer)).is_ok()
}

pub fn random_uuid() -> String {
  let mut bytes = [0u8; 16];
  random_bytes(&mut bytes);
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
  format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

h!(get_random_values(scope, args, rv) {
  need(args, 1, "getRandomValues", "Crypto")?;
  let value = args.get(0);
  let view = v8::Local::<v8::ArrayBufferView>::try_from(value).map_err(|_| Throw::Type("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.".into()))?;
  if value.is_float32_array() || value.is_float64_array() || value.is_data_view() {
    return Err(Throw::Dom("TypeMismatchError", "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type 'Float32', which is not an integer array type.".into()));
  }
  let length = view.byte_length();
  if length > 65536 {
    return Err(Throw::Dom("QuotaExceededError", format!("Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length ({length}) exceeds the number of bytes of entropy available via this API (65536).")));
  }
  let mut bytes = vec![0u8; length];
  let realm = host::realm_of_context(scope);
  let label = with(|host| host.realms[realm as usize].label);
  let forced = if length == 128 { crate::impls::trace::forced_key(label) } else { None };
  match forced {
    Some(key) => bytes.copy_from_slice(&key[..length]),
    None => random_bytes(&mut bytes),
  }
  if length == 128 {
    crate::impls::trace::session_key(label, &bytes);
  }
  if let Some(buffer) = view.buffer(scope) {
    let offset = view.byte_offset();
    if let Some(data) = buffer.data() {
      unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), (data.as_ptr() as *mut u8).add(offset), length);
      }
    }
  }
  rv.set(value);
  Ok(())
});

h!(crypto_random_uuid(scope, args, rv) {
  set_str(scope, rv, &random_uuid())
});

h!(crypto_subtle(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  let object = crate::impls::window::singleton(scope, realm, "subtle", "SubtleCrypto", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

fn bytes_of<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Option<Vec<u8>> {
  if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
    let mut bytes = vec![0u8; view.byte_length()];
    view.copy_contents(&mut bytes);
    return Some(bytes);
  }
  if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
    return Some(crate::impls::frames::buffer_bytes(buffer));
  }
  let object = value.to_object(scope)?;
  let id = host::obj_id(scope, object)?;
  host::data_ref::<BlobData, _>(id, |blob| blob.bytes.clone())
}

h!(subtle_digest(scope, args, rv) {
  use sha2::Digest;
  let algorithm = if args.get(0).is_string() { arg_string(scope, args, 0)? } else { dict_string(scope, args.get(0), "name").unwrap_or_default() };
  let data = bytes_of(scope, args.get(1)).unwrap_or_default();
  let digest: Vec<u8> = match algorithm.to_ascii_uppercase().as_str() {
    "SHA-256" => sha2::Sha256::digest(&data).to_vec(),
    "SHA-384" => sha2::Sha384::digest(&data).to_vec(),
    "SHA-512" => sha2::Sha512::digest(&data).to_vec(),
    _ => Vec::new(),
  };
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  if digest.is_empty() {
    let message = v8_str(scope, "Algorithm: Unrecognized name");
    let error = crate::impls::dom_exception(scope, "NotSupportedError", &message.to_rust_string_lossy(scope));
    resolver.reject(scope, error);
  } else {
    let buffer = crate::impls::frames::new_array_buffer(scope, &digest);
    resolver.resolve(scope, buffer.into());
  }
  rv.set(resolver.get_promise(scope).into());
  Ok(())
});

h!(blob_constructor(scope, args, rv) {
  let mut bytes = Vec::new();
  if let Ok(parts) = v8::Local::<v8::Array>::try_from(args.get(0)) {
    for index in 0..parts.length() {
      let Some(part) = parts.get_index(scope, index) else { continue };
      if part.is_string() {
        bytes.extend(part.to_rust_string_lossy(scope).into_bytes());
      } else if let Some(data) = bytes_of(scope, part) {
        bytes.extend(data);
      } else {
        bytes.extend(part.to_rust_string_lossy(scope).into_bytes());
      }
    }
  }
  let kind = dict_string(scope, args.get(1), "type").unwrap_or_default().to_ascii_lowercase();
  host::adopt_this(scope, args.this(), Backing::Data(Box::new(BlobData { bytes, kind })));
  Ok(())
});

h!(blob_size(scope, args, rv) {
  let size = host::this_data::<BlobData, _>(scope, args, |blob| blob.bytes.len())?;
  rv.set_double(size as f64);
  Ok(())
});

h!(blob_type(scope, args, rv) {
  let kind = host::this_data::<BlobData, _>(scope, args, |blob| blob.kind.clone())?;
  set_str(scope, rv, &kind)
});

h!(blob_text(scope, args, rv) {
  let bytes = host::this_data::<BlobData, _>(scope, args, |blob| blob.bytes.clone())?;
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  let text = v8_str(scope, &String::from_utf8_lossy(&bytes)).into();
  resolver.resolve(scope, text);
  rv.set(resolver.get_promise(scope).into());
  Ok(())
});

h!(blob_array_buffer(scope, args, rv) {
  let bytes = host::this_data::<BlobData, _>(scope, args, |blob| blob.bytes.clone())?;
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  let buffer = crate::impls::frames::new_array_buffer(scope, &bytes);
  resolver.resolve(scope, buffer.into());
  rv.set(resolver.get_promise(scope).into());
  Ok(())
});

h!(text_encoder_constructor(scope, args, rv) {
  host::adopt_this(scope, args.this(), Backing::Plain);
  Ok(())
});

h!(text_encoder_encoding(scope, args, rv) {
  set_str(scope, rv, "utf-8")
});

h!(text_encoder_encode(scope, args, rv) {
  let text = if args.length() > 0 && !args.get(0).is_undefined() { arg_string(scope, args, 0)? } else { String::new() };
  let bytes = text.into_bytes();
  let length = bytes.len();
  let buffer = crate::impls::frames::new_array_buffer(scope, &bytes);
  let array = v8::Uint8Array::new(scope, buffer, 0, length).unwrap();
  rv.set(array.into());
  Ok(())
});

pub struct DecoderData {
  pub label: String,
  pub fatal: bool,
  pub ignore_bom: bool,
}

h!(text_decoder_constructor(scope, args, rv) {
  let label = if args.length() > 0 && !args.get(0).is_undefined() { arg_string(scope, args, 0)?.trim().to_ascii_lowercase() } else { "utf-8".into() };
  let label = match label.as_str() {
    "utf8" | "utf-8" | "unicode-1-1-utf-8" => "utf-8".to_string(),
    "utf-16le" | "utf-16" => "utf-16le".to_string(),
    "latin1" | "iso-8859-1" | "ascii" | "windows-1252" | "us-ascii" => "windows-1252".to_string(),
    other => return Err(Throw::Range(format!("Failed to construct 'TextDecoder': The encoding label provided ('{other}') is invalid."))),
  };
  let fatal = dict_bool(scope, args.get(1), "fatal").unwrap_or(false);
  let ignore_bom = dict_bool(scope, args.get(1), "ignoreBOM").unwrap_or(false);
  host::adopt_this(scope, args.this(), Backing::Data(Box::new(DecoderData { label, fatal, ignore_bom })));
  Ok(())
});

h!(text_decoder_decode(scope, args, rv) {
  let (label, fatal, ignore_bom) = host::this_data::<DecoderData, _>(scope, args, |data| (data.label.clone(), data.fatal, data.ignore_bom))?;
  let bytes = if args.length() > 0 && !args.get(0).is_undefined() { bytes_of(scope, args.get(0)).ok_or_else(|| Throw::Type("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.".into()))? } else { Vec::new() };
  let text = match label.as_str() {
    "utf-16le" => {
      let units: Vec<u16> = bytes.chunks(2).map(|chunk| u16::from_le_bytes([chunk[0], *chunk.get(1).unwrap_or(&0)])).collect();
      String::from_utf16_lossy(&units)
    }
    "windows-1252" => bytes.iter().map(|byte| *byte as char).collect(),
    _ => {
      let slice = if !ignore_bom && bytes.starts_with(&[0xef, 0xbb, 0xbf]) { &bytes[3..] } else { &bytes[..] };
      if fatal {
        String::from_utf8(slice.to_vec()).map_err(|_| Throw::Type("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.".into()))?
      } else {
        String::from_utf8_lossy(slice).into_owned()
      }
    }
  };
  set_str(scope, rv, &text)
});

h!(text_decoder_encoding(scope, args, rv) {
  let label = host::this_data::<DecoderData, _>(scope, args, |data| data.label.clone())?;
  set_str(scope, rv, &label)
});

h!(text_decoder_fatal(scope, args, rv) {
  let fatal = host::this_data::<DecoderData, _>(scope, args, |data| data.fatal)?;
  rv.set_bool(fatal);
  Ok(())
});

h!(search_params_constructor(scope, args, rv) {
  let init = args.get(0);
  let mut pairs = Vec::new();
  if init.is_string() {
    let text = init.to_rust_string_lossy(scope);
    pairs = url::form_urlencoded::parse(text.trim_start_matches('?').as_bytes()).into_owned().collect();
  } else if let Ok(array) = v8::Local::<v8::Array>::try_from(init) {
    for index in 0..array.length() {
      if let Some(pair) = array.get_index(scope, index).and_then(|value| v8::Local::<v8::Array>::try_from(value).ok()) {
        let name = pair.get_index(scope, 0).map(|value| value.to_rust_string_lossy(scope)).unwrap_or_default();
        let value = pair.get_index(scope, 1).map(|value| value.to_rust_string_lossy(scope)).unwrap_or_default();
        pairs.push((name, value));
      }
    }
  } else if init.is_object() {
    let object = init.to_object(scope).unwrap();
    if let Some(names) = object.get_own_property_names(scope, Default::default()) {
      for index in 0..names.length() {
        let key = names.get_index(scope, index).unwrap();
        let value = object.get(scope, key).unwrap();
        pairs.push((key.to_rust_string_lossy(scope), value.to_rust_string_lossy(scope)));
      }
    }
  }
  host::adopt_this(scope, args.this(), Backing::Data(Box::new(SearchParams { pairs })));
  Ok(())
});

fn serialize_params(pairs: &[(String, String)]) -> String {
  url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs.iter()).finish()
}

h!(search_params_to_string(scope, args, rv) {
  let text = host::this_data::<SearchParams, _>(scope, args, |data| serialize_params(&data.pairs))?;
  set_str(scope, rv, &text)
});

h!(search_params_get(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  let value = host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| value.clone()))?;
  set_opt_str(scope, rv, value.as_deref())
});

h!(search_params_has(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  let found = host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.iter().any(|(key, _)| *key == name))?;
  rv.set_bool(found);
  Ok(())
});

h!(search_params_append(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  let value = arg_string(scope, args, 1)?;
  host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.push((name, value)))?;
  Ok(())
});

h!(search_params_set(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  let value = arg_string(scope, args, 1)?;
  host::this_data::<SearchParams, _>(scope, args, |data| {
    data.pairs.retain(|(key, _)| *key != name);
    data.pairs.push((name, value));
  })?;
  Ok(())
});

h!(search_params_size(scope, args, rv) {
  let size = host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.len())?;
  rv.set_uint32(size as u32);
  Ok(())
});

h!(search_params_for_each(scope, args, rv) {
  let callback = args.get(0);
  if !callback.is_function() {
    return Err(Throw::Type("Failed to execute 'forEach' on 'URLSearchParams': The callback provided as parameter 1 is not a function.".into()));
  }
  let pairs = host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.clone())?;
  let this_arg = args.get(1);
  let owner: v8::Local<v8::Value> = args.this().into();
  for (name, value) in pairs {
    let name = v8_str(scope, &name).into();
    let value = v8_str(scope, &value).into();
    let function = v8::Local::<v8::Function>::try_from(callback).unwrap();
    if function.call(scope, this_arg, &[value, name, owner]).is_none() {
      return Err(Throw::Pending);
    }
  }
  Ok(())
});

h!(search_params_delete(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.retain(|(key, _)| *key != name))?;
  Ok(())
});

h!(search_params_get_all(scope, args, rv) {
  let name = arg_string(scope, args, 0)?;
  let values = host::this_data::<SearchParams, _>(scope, args, |data| data.pairs.iter().filter(|(key, _)| *key == name).map(|(_, value)| value.clone()).collect::<Vec<_>>())?;
  rv.set(string_array(scope, &values).into());
  Ok(())
});

h!(feature_policy(scope, args, rv) {
  let realm = host::realm_of_context(scope);
  let object = crate::impls::window::singleton(scope, realm, "featurePolicy", "FeaturePolicy", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

pub struct ChannelData {
  pub name: String,
  pub origin: String,
  pub closed: bool,
}

thread_local! {
  static CHANNELS: RefCell<Vec<ObjId>> = const { RefCell::new(Vec::new()) };
}

h!(broadcast_constructor(scope, args, rv) {
  if args.length() == 0 {
    return Err(Throw::Type("Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.".into()));
  }
  let name = arg_string(scope, args, 0)?;
  let realm = host::realm_of_context(scope);
  let origin = with(|host| host.realms[realm as usize].origin.clone());
  let id = host::adopt_this(scope, args.this(), Backing::Data(Box::new(ChannelData { name, origin, closed: false })));
  CHANNELS.with(|channels| channels.borrow_mut().push(id));
  Ok(())
});

h!(broadcast_name(scope, args, rv) {
  let name = host::this_data::<ChannelData, _>(scope, args, |data| data.name.clone())?;
  set_str(scope, rv, &name)
});

h!(broadcast_close(scope, args, rv) {
  host::this_data::<ChannelData, _>(scope, args, |data| data.closed = true)?;
  Ok(())
});

h!(broadcast_post(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let (name, origin, closed) = host::data_ref::<ChannelData, _>(id, |data| (data.name.clone(), data.origin.clone(), data.closed)).ok_or(Throw::Type("Illegal invocation".into()))?;
  if closed {
    return Err(Throw::Dom("InvalidStateError", "Failed to execute 'postMessage' on 'BroadcastChannel': Channel is closed".into()));
  }
  let targets: Vec<ObjId> = CHANNELS.with(|channels| channels.borrow().clone()).into_iter().filter(|other| *other != id && host::data_ref::<ChannelData, _>(*other, |data| !data.closed && data.name == name && data.origin == origin).unwrap_or(false)).collect();
  for target in targets {
    let realm = with(|host| host.objects[target as usize].realm);
    let copy = crate::impls::frames::clone_value(scope, args.get(0), realm)?;
    let copy = v8::Global::new(scope, copy);
    let origin = origin.clone();
    host::queue_task(realm, Box::new(move |scope| {
      if host::data_ref::<ChannelData, _>(target, |data| data.closed).unwrap_or(true) {
        return;
      }
      let stamp = crate::impls::performance::now(realm);
      let mut event = host::EventData::new("message", false, false, true, stamp);
      event.data = Some(copy);
      event.origin = origin;
      let (event_id, _) = crate::impls::events::create_event(scope, realm, "MessageEvent", event);
      crate::impls::events::dispatch(scope, target, event_id);
    }));
  }
  Ok(())
});

pub struct MessageChannelData {
  pub port1: Option<v8::Global<v8::Object>>,
  pub port2: Option<v8::Global<v8::Object>>,
}

pub struct PortData {
  pub peer: Option<ObjId>,
  pub closed: bool,
}

h!(message_channel_constructor(scope, args, rv) {
  let realm = host::realm_of_context(scope);
  let channel_id = host::adopt_this(scope, args.this(), Backing::Data(Box::new(MessageChannelData { port1: None, port2: None })));
  let port1 = host::wrap_new(scope, Backing::Data(Box::new(PortData { peer: None, closed: false })), realm, "MessagePort");
  let port2 = host::wrap_new(scope, Backing::Data(Box::new(PortData { peer: None, closed: false })), realm, "MessagePort");
  let id1 = host::obj_id(scope, port1).unwrap_or(0);
  let id2 = host::obj_id(scope, port2).unwrap_or(0);
  host::data_mut::<PortData, _>(id1, |data| data.peer = Some(id2));
  host::data_mut::<PortData, _>(id2, |data| data.peer = Some(id1));
  host::data_mut::<MessageChannelData, _>(channel_id, |data| {
    data.port1 = Some(v8::Global::new(scope, port1));
    data.port2 = Some(v8::Global::new(scope, port2));
  });
  Ok(())
});

h!(message_channel_port1(scope, args, rv) {
  let port = host::this_data::<MessageChannelData, _>(scope, args, |data| data.port1.clone())?;
  match port {
    Some(port) => rv.set(v8::Local::new(scope, &port).into()),
    None => rv.set_null(),
  }
  Ok(())
});

h!(message_channel_port2(scope, args, rv) {
  let port = host::this_data::<MessageChannelData, _>(scope, args, |data| data.port2.clone())?;
  match port {
    Some(port) => rv.set(v8::Local::new(scope, &port).into()),
    None => rv.set_null(),
  }
  Ok(())
});

h!(port_post(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let (peer, closed) = host::data_ref::<PortData, _>(id, |data| (data.peer, data.closed)).ok_or(Throw::Type("Illegal invocation".into()))?;
  if closed {
    return Ok(());
  }
  let Some(peer) = peer else { return Ok(()) };
  let realm = with(|host| host.objects[peer as usize].realm);
  let copy = crate::impls::frames::clone_value(scope, args.get(0), realm)?;
  let copy = v8::Global::new(scope, copy);
  host::queue_task(realm, Box::new(move |scope| {
    if host::data_ref::<PortData, _>(peer, |data| data.closed).unwrap_or(true) {
      return;
    }
    let stamp = crate::impls::performance::now(realm);
    let mut event = host::EventData::new("message", false, false, true, stamp);
    event.data = Some(copy);
    let (event_id, _) = crate::impls::events::create_event(scope, realm, "MessageEvent", event);
    crate::impls::events::dispatch(scope, peer, event_id);
  }));
  Ok(())
});

h!(port_start(scope, args, rv) {
  let _ = host::this_obj(scope, args)?;
  Ok(())
});

h!(port_close(scope, args, rv) {
  host::this_data::<PortData, _>(scope, args, |data| data.closed = true)?;
  Ok(())
});

pub fn create_traversal<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>, rv: &mut v8::ReturnValue<'s, v8::Value>, iface: &str) -> crate::bindings::Res {
  let root = arg_node(scope, args, 0, if iface == "TreeWalker" { "createTreeWalker" } else { "createNodeIterator" }, "Document")?;
  let what_to_show = if args.length() > 1 && !args.get(1).is_undefined() { arg_u32(scope, args, 1)? } else { 0xFFFFFFFF };
  let filter = if args.length() > 2 && !args.get(2).is_null_or_undefined() { Some(v8::Global::new(scope, args.get(2))) } else { None };
  let realm = host::realm_of_context(scope);
  let data = TraversalData { root, current: root, what_to_show, filter, before_reference: true, walker: iface == "TreeWalker" };
  let object = host::wrap_new(scope, Backing::Data(Box::new(data)), realm, iface);
  rv.set(object.into());
  Ok(())
}

fn accept<'s>(scope: &mut v8::PinScope<'s, '_>, node: NodeId, what_to_show: u32, filter: &Option<v8::Global<v8::Value>>) -> Result<u32, Throw> {
  let node_type = dom(|dom| dom.node(node).node_type()) as u32;
  if what_to_show & (1 << (node_type - 1)) == 0 {
    return Ok(3);
  }
  let Some(filter) = filter else { return Ok(1) };
  let filter = v8::Local::new(scope, filter);
  let node_value = host::wrap_node(scope, node).into();
  let result = if filter.is_function() {
    let undefined = v8::undefined(scope).into();
    call_function(scope, filter, undefined, &[node_value], "node filter")
  } else {
    let object = filter.to_object(scope).ok_or(Throw::Pending)?;
    let method = get_prop(scope, object, "acceptNode").ok_or(Throw::Pending)?;
    call_function(scope, method, filter, &[node_value], "node filter")
  };
  Ok(result.and_then(|value| value.uint32_value(scope)).unwrap_or(1))
}

h!(iterator_next_node(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let (root, mut current, what_to_show, filter, mut before) = host::data_ref::<TraversalData, _>(id, |data| (data.root, data.current, data.what_to_show, data.filter.as_ref().map(v8::Global::clone), data.before_reference)).ok_or(Throw::Type("Illegal invocation".into()))?;
  loop {
    if before {
      before = false;
    } else {
      match dom(|dom| dom.following(current, root)) {
        Some(next) => current = next,
        None => {
          rv.set_null();
          return Ok(());
        }
      }
    }
    if accept(scope, current, what_to_show, &filter)? == 1 {
      host::data_mut::<TraversalData, _>(id, |data| {
        data.current = current;
        data.before_reference = false;
      });
      return set_node(scope, rv, Some(current));
    }
  }
});

h!(walker_next_node(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let (root, mut current, what_to_show, filter) = host::data_ref::<TraversalData, _>(id, |data| (data.root, data.current, data.what_to_show, data.filter.as_ref().map(v8::Global::clone))).ok_or(Throw::Type("Illegal invocation".into()))?;
  loop {
    let next = dom(|dom| dom.following(current, root));
    let Some(next) = next else {
      rv.set_null();
      return Ok(());
    };
    current = next;
    if accept(scope, current, what_to_show, &filter)? == 1 {
      host::data_mut::<TraversalData, _>(id, |data| data.current = current);
      return set_node(scope, rv, Some(current));
    }
  }
});

h!(traversal_root(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let root = host::data_ref::<TraversalData, _>(id, |data| data.root);
  set_node(scope, rv, root)
});

h!(walker_current(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let current = host::data_ref::<TraversalData, _>(id, |data| data.current);
  set_node(scope, rv, current)
});

h!(walker_set_current(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let node = arg_node(scope, args, 0, "currentNode", "TreeWalker")?;
  host::data_mut::<TraversalData, _>(id, |data| data.current = node);
  Ok(())
});

h!(dom_parser_constructor(scope, args, rv) {
  host::adopt_this(scope, args.this(), Backing::Plain);
  Ok(())
});

h!(dom_parser_parse(scope, args, rv) {
  need(args, 2, "parseFromString", "DOMParser")?;
  let source = arg_string(scope, args, 0)?;
  let kind = arg_string(scope, args, 1)?;
  let realm = host::realm_of_context(scope);
  let is_html = kind == "text/html";
  let url = with(|host| host.realms[realm as usize].url.clone());
  let doc = host::dom_mut(|dom| dom.create_document(None, &url, is_html));
  host::dom_mut(|dom| dom.doc_data_mut(doc).ready_state = "complete");
  crate::html::parse_inert_document(doc, &source);
  let id = host::add_object(Backing::Node(doc), realm);
  with(|host| host.dom.node_mut(doc).obj = Some(id));
  let object = host::create_wrapper(scope, id, if is_html { "HTMLDocument" } else { "XMLDocument" });
  rv.set(object.into());
  Ok(())
});

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  vec![
    ("DOMStringList", "length", Get, string_list_length),
    ("DOMStringList", "item", Method, string_list_item),
    ("DOMStringList", "contains", Method, string_list_contains),
    ("Storage", "getItem", Method, storage_get_item),
    ("Storage", "setItem", Method, storage_set_item),
    ("Storage", "removeItem", Method, storage_remove_item),
    ("Storage", "clear", Method, storage_clear),
    ("Storage", "key", Method, storage_key_method),
    ("Storage", "length", Get, storage_length),
    ("MediaQueryList", "matches", Get, media_matches),
    ("MediaQueryList", "media", Get, media_text),
    ("MediaQueryList", "addListener", Method, noop),
    ("MediaQueryList", "removeListener", Method, noop),
    ("IdleDeadline", "timeRemaining", Method, idle_time_remaining),
    ("IdleDeadline", "didTimeout", Get, idle_did_timeout),
    ("Crypto", "getRandomValues", Method, get_random_values),
    ("Crypto", "randomUUID", Method, crypto_random_uuid),
    ("Crypto", "subtle", Get, crypto_subtle),
    ("SubtleCrypto", "digest", Method, subtle_digest),
    ("Blob", "constructor", Construct, blob_constructor),
    ("Blob", "size", Get, blob_size),
    ("Blob", "type", Get, blob_type),
    ("Blob", "text", Method, blob_text),
    ("Blob", "arrayBuffer", Method, blob_array_buffer),
    ("TextEncoder", "constructor", Construct, text_encoder_constructor),
    ("TextEncoder", "encoding", Get, text_encoder_encoding),
    ("TextEncoder", "encode", Method, text_encoder_encode),
    ("TextDecoder", "constructor", Construct, text_decoder_constructor),
    ("TextDecoder", "decode", Method, text_decoder_decode),
    ("TextDecoder", "encoding", Get, text_decoder_encoding),
    ("TextDecoder", "fatal", Get, text_decoder_fatal),
    ("URLSearchParams", "constructor", Construct, search_params_constructor),
    ("URLSearchParams", "toString", Method, search_params_to_string),
    ("URLSearchParams", "get", Method, search_params_get),
    ("URLSearchParams", "has", Method, search_params_has),
    ("URLSearchParams", "append", Method, search_params_append),
    ("URLSearchParams", "set", Method, search_params_set),
    ("URLSearchParams", "size", Get, search_params_size),
    ("URLSearchParams", "forEach", Method, search_params_for_each),
    ("URLSearchParams", "delete", Method, search_params_delete),
    ("URLSearchParams", "getAll", Method, search_params_get_all),
    ("Document", "featurePolicy", Get, feature_policy),
    ("NodeIterator", "nextNode", Method, iterator_next_node),
    ("NodeIterator", "root", Get, traversal_root),
    ("TreeWalker", "nextNode", Method, walker_next_node),
    ("TreeWalker", "root", Get, traversal_root),
    ("TreeWalker", "currentNode", Get, walker_current),
    ("TreeWalker", "currentNode", Set, walker_set_current),
    ("DOMParser", "constructor", Construct, dom_parser_constructor),
    ("BroadcastChannel", "constructor", Construct, broadcast_constructor),
    ("BroadcastChannel", "name", Get, broadcast_name),
    ("BroadcastChannel", "close", Method, broadcast_close),
    ("BroadcastChannel", "postMessage", Method, broadcast_post),
    ("MessageChannel", "constructor", Construct, message_channel_constructor),
    ("MessageChannel", "port1", Get, message_channel_port1),
    ("MessageChannel", "port2", Get, message_channel_port2),
    ("MessagePort", "postMessage", Method, port_post),
    ("MessagePort", "start", Method, port_start),
    ("MessagePort", "close", Method, port_close),
    ("DOMParser", "parseFromString", Method, dom_parser_parse),
  ]
}
