use super::util::*;
use crate::bindings::{v8_str, Kind, Throw};
use crate::h;
use crate::host::{self, Backing};
use crate::impls::Entry;

pub struct Profile {
  pub user_agent: String,
  pub platform: String,
  pub languages: Vec<String>,
  pub hardware_concurrency: u32,
  pub device_memory: f64,
  pub webdriver: bool,
  pub screen: [f64; 7],
  pub navigator: serde_json::Value,
  pub ua_data: serde_json::Value,
  pub public_address: String,
}

pub fn profile() -> &'static Profile {
  thread_local! {
    static PROFILE: std::cell::OnceCell<&'static Profile> = const { std::cell::OnceCell::new() };
  }
  PROFILE.with(|slot| *slot.get_or_init(|| Box::leak(Box::new(build_profile()))))
}

fn build_profile() -> Profile {
  {
    let navigator = crate::machine::file("navigator.json");
    let ua_data = crate::machine::file("user-agent-data.json");
    let machine = crate::machine::profile();
    let number = |path: &[&str]| path.iter().try_fold(machine?, |value, key| value.get(*key)).and_then(|value| value.as_f64());
    let identity = crate::session::current().identity.clone();
    let screen = |key: &str, recorded: f64| identity.as_ref().and_then(|identity| identity.screen_metric(key)).or_else(|| number(&["screen", key])).unwrap_or(recorded);
    Profile {
      user_agent: std::env::var("CF_USER_AGENT").ok().or_else(|| machine.and_then(|value| value["userAgent"].as_str()).map(String::from)).unwrap_or_else(|| crate::impls::window::USER_AGENT.to_string()),
      platform: machine.and_then(|value| value["platform"].as_str()).unwrap_or("Linux x86_64").into(),
      languages: identity.as_ref().map(|identity| identity.languages.clone()).or_else(|| machine.and_then(|value| value["languages"].as_array()).map(|list| list.iter().filter_map(|item| item.as_str().map(String::from)).collect())).unwrap_or_else(|| vec!["en-US".into(), "en".into()]),
      hardware_concurrency: identity.as_ref().map(|identity| identity.cores).or_else(|| number(&["hardwareConcurrency"]).map(|value| value as u32)).unwrap_or(8),
      device_memory: identity.as_ref().map(|identity| identity.memory as f64).or_else(|| number(&["deviceMemory"])).or_else(|| navigator.get("deviceMemory").and_then(|value| value.as_f64())).unwrap_or(8.0),
      webdriver: std::env::var("CF_WEBDRIVER").map(|value| value == "1").unwrap_or(false),
      screen: [screen("width", 1920.0), screen("height", 1080.0), screen("availWidth", 1920.0), screen("availHeight", 1080.0), screen("colorDepth", 24.0), screen("availLeft", 0.0), screen("availTop", 0.0)],
      navigator,
      ua_data,
      public_address: std::env::var("CF_PUBLIC_ADDRESS").unwrap_or_else(|_| "".into()),
    }
  }
}

h!(user_agent(scope, args, rv) {
  set_str(scope, rv, &profile().user_agent)
});

h!(app_version(scope, args, rv) {
  set_str(scope, rv, profile().user_agent.trim_start_matches("Mozilla/"))
});

h!(platform(scope, args, rv) {
  set_str(scope, rv, &profile().platform)
});

h!(language(scope, args, rv) {
  set_str(scope, rv, &profile().languages[0])
});

h!(languages(scope, args, rv) {
  let realm = host::realm_of_context(scope);
  let cached = host::with(|host| host.misc.get("languages").and_then(|value| value.downcast_ref::<Vec<(u32, v8::Global<v8::Value>)>>()).and_then(|list| list.iter().find(|(owner, _)| *owner == realm).map(|(_, value)| v8::Global::clone(value))));
  if let Some(cached) = cached {
    rv.set(v8::Local::new(scope, &cached));
    return Ok(());
  }
  let array = string_array(scope, &profile().languages);
  array.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
  let value: v8::Local<v8::Value> = array.into();
  let global = v8::Global::new(scope, value);
  host::with(|host| {
    let entry = host.misc.entry("languages").or_insert_with(|| Box::new(Vec::<(u32, v8::Global<v8::Value>)>::new()));
    if let Some(list) = entry.downcast_mut::<Vec<(u32, v8::Global<v8::Value>)>>() {
      list.push((realm, global));
    }
  });
  rv.set(value);
  Ok(())
});

h!(hardware_concurrency(scope, args, rv) {
  rv.set_uint32(profile().hardware_concurrency);
  Ok(())
});

h!(device_memory(scope, args, rv) {
  rv.set_double(profile().device_memory);
  Ok(())
});

h!(webdriver(scope, args, rv) {
  rv.set_bool(profile().webdriver);
  Ok(())
});

h!(recorded_value(scope, args, rv) {
  let name = member_name(args);
  let value = profile().navigator.get(&name).cloned();
  match value {
    Some(value) => rv.set(json_to_v8(scope, &value)),
    None => rv.set_undefined(),
  }
  Ok(())
});

h!(fixed_string(scope, args, rv) {
  let name = member_name(args);
  let value = match name.as_str() {
    "appCodeName" => "Mozilla",
    "appName" => "Netscape",
    "product" => "Gecko",
    "productSub" => "20030107",
    "vendor" => "Google Inc.",
    _ => "",
  };
  set_str(scope, rv, value)
});

h!(true_getter(scope, args, rv) {
  rv.set_bool(true);
  Ok(())
});

h!(zero_getter(scope, args, rv) {
  rv.set_int32(0);
  Ok(())
});

macro_rules! navigator_singleton {
  ($name:ident, $key:expr, $iface:expr) => {
    h!($name(scope, args, rv) {
      let id = host::this_obj(scope, args)?;
      let realm = crate::impls::window::singleton_realm(id);
      let object = crate::impls::window::singleton(scope, realm, $key, $iface, || Backing::Plain);
      rv.set(object.into());
      Ok(())
    });
  };
}

navigator_singleton!(user_agent_data, "userAgentData", "NavigatorUAData");
navigator_singleton!(connection, "connection", "NetworkInformation");
navigator_singleton!(permissions, "permissions", "Permissions");
navigator_singleton!(media_devices, "mediaDevices", "MediaDevices");
navigator_singleton!(storage, "storage", "StorageManager");
navigator_singleton!(scheduling, "scheduling", "Scheduling");
navigator_singleton!(user_activation, "userActivation", "UserActivation");
navigator_singleton!(geolocation, "geolocation", "Geolocation");
navigator_singleton!(media_capabilities, "mediaCapabilities", "MediaCapabilities");
navigator_singleton!(media_session, "mediaSession", "MediaSession");
navigator_singleton!(clipboard, "clipboard", "Clipboard");
navigator_singleton!(credentials, "credentials", "CredentialsContainer");
navigator_singleton!(keyboard, "keyboard", "Keyboard");
navigator_singleton!(locks, "locks", "LockManager");
navigator_singleton!(service_worker, "serviceWorker", "ServiceWorkerContainer");
navigator_singleton!(gpu, "gpu", "GPU");
navigator_singleton!(ink, "ink", "Ink");
navigator_singleton!(hid, "hid", "HID");
navigator_singleton!(usb, "usb", "USB");
navigator_singleton!(serial, "serial", "Serial");
navigator_singleton!(bluetooth, "bluetooth", "Bluetooth");
navigator_singleton!(presentation, "presentation", "Presentation");
navigator_singleton!(wake_lock, "wakeLock", "WakeLock");
navigator_singleton!(xr, "xr", "XRSystem");
navigator_singleton!(virtual_keyboard, "virtualKeyboard", "VirtualKeyboard");
navigator_singleton!(window_controls_overlay, "windowControlsOverlay", "WindowControlsOverlay");
navigator_singleton!(managed, "managed", "NavigatorManagedData");
navigator_singleton!(device_posture, "devicePosture", "DevicePosture");
navigator_singleton!(login, "login", "NavigatorLogin");
navigator_singleton!(protected_audience, "protectedAudience", "ProtectedAudience");
navigator_singleton!(temporary_storage, "webkitTemporaryStorage", "DeprecatedStorageQuota");
navigator_singleton!(persistent_storage, "webkitPersistentStorage", "DeprecatedStorageQuota");

h!(can_share(scope, args, rv) {
  rv.set_bool(false);
  Ok(())
});

h!(share(scope, args, rv) {
  crate::impls::device::reject_dom(scope, rv, "NotAllowedError", "Failed to execute 'share' on 'Navigator': Must be handling a user gesture to perform a share request.")
});

h!(java_enabled(scope, args, rv) {
  rv.set_bool(false);
  Ok(())
});

fn screen_detached<'s>(scope: &mut v8::PinScope<'s, '_>, args: &v8::FunctionCallbackArguments<'s>) -> bool {
  host::this_obj(scope, args).map(|id| crate::impls::window::is_detached(crate::impls::window::singleton_realm(id))).unwrap_or(false)
}

h!(screen_is_extended(scope, args, rv) {
  if screen_detached(scope, args) {
    rv.set_undefined();
  } else {
    rv.set_bool(false);
  }
  Ok(())
});

h!(screen_value(scope, args, rv) {
  let name = member_name(args);
  if screen_detached(scope, args) {
    rv.set_double(if matches!(name.as_str(), "colorDepth" | "pixelDepth") { 24.0 } else { 0.0 });
    return Ok(());
  }
  let screen = profile().screen;
  let value = match name.as_str() {
    "width" => screen[0],
    "height" => screen[1],
    "availWidth" => screen[2],
    "availHeight" => screen[3],
    "colorDepth" | "pixelDepth" => screen[4],
    "availLeft" => screen[5],
    "availTop" => screen[6],
    other => crate::machine::shape_value("screen", other).and_then(|value| value.as_f64()).unwrap_or(0.0),
  };
  rv.set_double(value);
  Ok(())
});

h!(screen_orientation(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let realm = crate::impls::window::singleton_realm(id);
  if crate::impls::window::is_detached(realm) {
    rv.set_null();
    return Ok(());
  }
  let object = crate::impls::window::singleton(scope, realm, "orientation", "ScreenOrientation", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

h!(orientation_type(scope, args, rv) {
  let screen = profile().screen;
  set_str(scope, rv, if screen[1] > screen[0] { "portrait-primary" } else { "landscape-primary" })
});

h!(ua_brands(scope, args, rv) {
  let id = host::this_obj(scope, args)?;
  let cached = host::with(|host| host.misc.get("uaBrands").and_then(|value| value.downcast_ref::<Vec<(u32, v8::Global<v8::Value>)>>()).and_then(|list| list.iter().find(|(owner, _)| *owner == id).map(|(_, value)| v8::Global::clone(value))));
  if let Some(cached) = cached {
    rv.set(v8::Local::new(scope, &cached));
    return Ok(());
  }
  let brands = profile().ua_data.get("brands").cloned().unwrap_or_default();
  let value = json_to_v8(scope, &brands);
  if let Some(array) = value.to_object(scope) {
    array.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
  }
  let global = v8::Global::new(scope, value);
  host::with(|host| {
    let entry = host.misc.entry("uaBrands").or_insert_with(|| Box::new(Vec::<(u32, v8::Global<v8::Value>)>::new()));
    if let Some(list) = entry.downcast_mut::<Vec<(u32, v8::Global<v8::Value>)>>() {
      list.push((id, global));
    }
  });
  rv.set(value);
  Ok(())
});

h!(ua_mobile(scope, args, rv) {
  rv.set_bool(profile().ua_data.get("mobile").and_then(|value| value.as_bool()).unwrap_or(false));
  Ok(())
});

h!(ua_platform(scope, args, rv) {
  set_str(scope, rv, profile().ua_data.get("platform").and_then(|value| value.as_str()).unwrap_or("Linux"))
});

h!(ua_high_entropy(scope, args, rv) {
  if args.length() == 0 {
    return crate::impls::device::reject_type(scope, rv, "Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': 1 argument required, but only 0 present.");
  }
  let items = match sequence_items(scope, args.get(0), "Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': The provided value cannot be converted to a sequence.") {
    Ok(items) => items,
    Err(Throw::Type(message)) => return crate::impls::device::reject_type(scope, rv, &message),
    Err(other) => return Err(other),
  };
  let mut hints = Vec::with_capacity(items.len());
  for item in items {
    let Some(text) = item.to_string(scope) else { return Err(Throw::Pending) };
    hints.push(text.to_rust_string_lossy(scope));
  }
  let data = &profile().ua_data;
  let high = data.get("highEntropy").cloned().unwrap_or_default();
  let mut out = serde_json::Map::new();
  out.insert("brands".into(), data.get("brands").cloned().unwrap_or_default());
  out.insert("mobile".into(), data.get("mobile").cloned().unwrap_or_default());
  out.insert("platform".into(), data.get("platform").cloned().unwrap_or_default());
  for hint in hints {
    if let Some(value) = high.get(&hint) {
      out.insert(hint, value.clone());
    }
  }
  let value = json_to_v8(scope, &serde_json::Value::Object(out));
  let resolver = v8::PromiseResolver::new(scope).unwrap();
  resolver.resolve(scope, value);
  rv.set(resolver.get_promise(scope).into());
  Ok(())
});

h!(ua_to_json(scope, args, rv) {
  let data = &profile().ua_data;
  let mut out = serde_json::Map::new();
  out.insert("brands".into(), data.get("brands").cloned().unwrap_or_default());
  out.insert("mobile".into(), data.get("mobile").cloned().unwrap_or_default());
  out.insert("platform".into(), data.get("platform").cloned().unwrap_or_default());
  rv.set(json_to_v8(scope, &serde_json::Value::Object(out)));
  Ok(())
});

h!(send_beacon(scope, args, rv) {
  rv.set_bool(true);
  Ok(())
});

h!(online(scope, args, rv) {
  rv.set_bool(true);
  Ok(())
});

h!(max_touch_points(scope, args, rv) {
  let value = profile().navigator.get("maxTouchPoints").and_then(|value| value.as_i64()).unwrap_or(0) as i32;
  rv.set_int32(value);
  Ok(())
});

h!(pdf_viewer_enabled(scope, args, rv) {
  let value = profile().navigator.get("pdfViewerEnabled").and_then(|value| value.as_bool()).unwrap_or(true);
  rv.set_bool(value);
  Ok(())
});

h!(do_not_track(scope, args, rv) {
  rv.set_null();
  Ok(())
});

h!(vendor_sub(scope, args, rv) {
  set_str(scope, rv, "")
});

h!(navigator_login(scope, args, rv) {
  let realm = crate::impls::window::realm_for_receiver(scope, args);
  let object = crate::impls::window::singleton(scope, realm, "navigator-login", "NavigatorLogin", || Backing::Plain);
  rv.set(object.into());
  Ok(())
});

h!(login_set_status(scope, args, rv) {
  host::this_obj(scope, args)?;
  need(args, 1, "setStatus", "NavigatorLogin")?;
  let status = arg_string(scope, args, 0)?;
  if status != "logged-in" && status != "logged-out" {
    return Err(Throw::Type(format!("Failed to execute 'setStatus' on 'NavigatorLogin': The provided value '{status}' is not a valid enum value of type LoginStatus.")));
  }
  crate::impls::device::resolve_undefined(scope, rv)
});

const CLIENT_CAPABILITIES: [(&str, bool); 24] = [
  ("conditionalCreate", true),
  ("conditionalGet", true),
  ("extension:appid", true),
  ("extension:appidExclude", true),
  ("extension:cmtgKey", false),
  ("extension:credBlob", true),
  ("extension:credProps", true),
  ("extension:credentialProtectionPolicy", true),
  ("extension:crossDeviceFallbackUrl", false),
  ("extension:enforceCredentialProtectionPolicy", true),
  ("extension:getCredBlob", true),
  ("extension:hmacCreateSecret", true),
  ("extension:largeBlob", true),
  ("extension:minPinLength", true),
  ("extension:payment", true),
  ("extension:prf", true),
  ("hybridTransport", true),
  ("immediateGet", true),
  ("passkeyPlatformAuthenticator", true),
  ("relatedOrigins", true),
  ("signalAllAcceptedCredentials", true),
  ("signalCurrentUserDetails", true),
  ("signalUnknownCredential", true),
  ("userVerifyingPlatformAuthenticator", true),
];

h!(get_client_capabilities(scope, args, rv) {
  let object = v8::Object::new(scope);
  for (name, supported) in CLIENT_CAPABILITIES {
    let value = v8::Boolean::new(scope, supported).into();
    set_prop(scope, object, name, value);
  }
  crate::impls::device::resolve_with(scope, rv, object.into())
});

pub fn entries() -> Vec<Entry> {
  use Kind::*;
  let _ = v8_str;
  vec![
    ("PublicKeyCredential", "getClientCapabilities", StaticMethod, get_client_capabilities),
    ("Navigator", "login", Get, navigator_login),
    ("NavigatorLogin", "setStatus", Method, login_set_status),
    ("Navigator", "userAgent", Get, user_agent),
    ("Navigator", "appVersion", Get, app_version),
    ("Navigator", "platform", Get, platform),
    ("Navigator", "language", Get, language),
    ("Navigator", "languages", Get, languages),
    ("Navigator", "hardwareConcurrency", Get, hardware_concurrency),
    ("Navigator", "deviceMemory", Get, device_memory),
    ("Navigator", "webdriver", Get, webdriver),
    ("Navigator", "appCodeName", Get, fixed_string),
    ("Navigator", "appName", Get, fixed_string),
    ("Navigator", "product", Get, fixed_string),
    ("Navigator", "productSub", Get, fixed_string),
    ("Navigator", "vendor", Get, fixed_string),
    ("Navigator", "vendorSub", Get, vendor_sub),
    ("Navigator", "cookieEnabled", Get, true_getter),
    ("Navigator", "pdfViewerEnabled", Get, pdf_viewer_enabled),
    ("Navigator", "onLine", Get, online),
    ("Navigator", "maxTouchPoints", Get, max_touch_points),
    ("Navigator", "doNotTrack", Get, do_not_track),
    ("Navigator", "cpuPerformance", Get, recorded_value),
    ("Navigator", "userAgentData", Get, user_agent_data),
    ("Navigator", "connection", Get, connection),
    ("Navigator", "permissions", Get, permissions),
    ("Navigator", "mediaDevices", Get, media_devices),
    ("Navigator", "storage", Get, storage),
    ("Navigator", "scheduling", Get, scheduling),
    ("Navigator", "userActivation", Get, user_activation),
    ("Navigator", "geolocation", Get, geolocation),
    ("Navigator", "mediaCapabilities", Get, media_capabilities),
    ("Navigator", "mediaSession", Get, media_session),
    ("Navigator", "clipboard", Get, clipboard),
    ("Navigator", "credentials", Get, credentials),
    ("Navigator", "keyboard", Get, keyboard),
    ("Navigator", "locks", Get, locks),
    ("Navigator", "serviceWorker", Get, service_worker),
    ("Navigator", "gpu", Get, gpu),
    ("Navigator", "ink", Get, ink),
    ("Navigator", "hid", Get, hid),
    ("Navigator", "usb", Get, usb),
    ("Navigator", "serial", Get, serial),
    ("Navigator", "bluetooth", Get, bluetooth),
    ("Navigator", "canShare", Method, can_share),
    ("Navigator", "share", Method, share),
    ("Navigator", "presentation", Get, presentation),
    ("Navigator", "wakeLock", Get, wake_lock),
    ("Navigator", "xr", Get, xr),
    ("Navigator", "virtualKeyboard", Get, virtual_keyboard),
    ("Navigator", "windowControlsOverlay", Get, window_controls_overlay),
    ("Navigator", "managed", Get, managed),
    ("Navigator", "devicePosture", Get, device_posture),
    ("Navigator", "login", Get, login),
    ("Navigator", "protectedAudience", Get, protected_audience),
    ("Navigator", "webkitTemporaryStorage", Get, temporary_storage),
    ("Navigator", "webkitPersistentStorage", Get, persistent_storage),
    ("Navigator", "javaEnabled", Method, java_enabled),
    ("Navigator", "sendBeacon", Method, send_beacon),
    ("Screen", "width", Get, screen_value),
    ("Screen", "height", Get, screen_value),
    ("Screen", "availWidth", Get, screen_value),
    ("Screen", "availHeight", Get, screen_value),
    ("Screen", "colorDepth", Get, screen_value),
    ("Screen", "pixelDepth", Get, screen_value),
    ("Screen", "availLeft", Get, screen_value),
    ("Screen", "availTop", Get, screen_value),
    ("Screen", "orientation", Get, screen_orientation),
    ("Screen", "isExtended", Get, screen_is_extended),
    ("ScreenOrientation", "angle", Get, zero_getter),
    ("ScreenOrientation", "type", Get, orientation_type),
    ("NavigatorUAData", "brands", Get, ua_brands),
    ("NavigatorUAData", "mobile", Get, ua_mobile),
    ("NavigatorUAData", "platform", Get, ua_platform),
    ("NavigatorUAData", "getHighEntropyValues", Method, ua_high_entropy),
    ("NavigatorUAData", "toJSON", Method, ua_to_json),
  ]
}
