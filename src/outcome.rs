use crate::drift::{Battery, Connection};
use std::fmt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
  Unchallenged,
  Passed,
  Escalated,
  Blocked,
  Failed,
  NotCleared,
}

impl fmt::Display for Verdict {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let text = match self {
      Verdict::Unchallenged => "not challenged: endpoint answered the first request",
      Verdict::Passed => "not escalated: passed without checkbox",
      Verdict::Escalated => "escalated: checkbox shown and clicked",
      Verdict::Blocked => "blocked: Cloudflare refused the request",
      Verdict::Failed => "failed: widget reported fail",
      Verdict::NotCleared => "not cleared",
    };
    out.write_str(text)
  }
}

#[derive(Clone, Debug)]
pub struct Fingerprint {
  pub machine: String,
  pub platform: String,
  pub chrome: String,
  pub gpu: String,
  pub cores: f64,
  pub memory: f64,
  pub screen: (f64, f64),
  pub device_pixel_ratio: f64,
  pub tls: &'static str,
}

impl fmt::Display for Fingerprint {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(out, "{} ({}, Chrome {}, {}, {} cores, {} GB, {}x{} @{}x), TLS {}", self.machine, self.platform, self.chrome, self.gpu, self.cores, self.memory, self.screen.0, self.screen.1, self.device_pixel_ratio, self.tls)
  }
}

#[derive(Clone, Debug)]
pub struct Exit {
  pub address: String,
  pub colo: String,
  pub country: String,
}

impl fmt::Display for Exit {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(out, "{} ({})", self.country, self.colo)
  }
}

#[derive(Clone, Copy, Debug)]
pub struct MachineState {
  pub seed: u64,
  pub battery: Battery,
  pub connection: Connection,
  pub storage_quota: f64,
}

impl fmt::Display for MachineState {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let state = if self.battery.charging { "charging" } else { "discharging" };
    write!(out, "seed {:#018x}, battery {:.0}% {state}, downlink {} Mbps, rtt {} ms ({}), quota {:.2} GiB", self.seed, self.battery.level * 100.0, self.connection.downlink, self.connection.rtt, self.connection.effective_type, self.storage_quota / 1_073_741_824.0)
  }
}

#[derive(Clone, Debug, Default)]
pub struct Clearance {
  pub url: String,
  pub host: String,
  pub cookies: Vec<(String, String)>,
  pub headers: Vec<(String, String)>,
  pub user_agent: String,
  pub exit_address: Option<String>,
}

impl Clearance {
  pub fn cookie(&self, name: &str) -> Option<&str> {
    self.cookies.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
  }

  pub fn cookie_header(&self) -> Option<String> {
    (!self.cookies.is_empty()).then(|| self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; "))
  }

  pub fn header(&self, name: &str) -> Option<&str> {
    self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
  }
}

#[derive(Clone, Debug)]
pub struct Outcome {
  /// Embedded mode only (local patch): token captured from the page's
  /// `cf-turnstile-response` input, if the widget completed.
  pub turnstile_token: Option<String>,
  /// Embedded mode only (local patch): page network responses recorded
  /// while solving, so callers can read bodies the page fetched itself.
  pub captured: Vec<crate::net::CapturedResponse>,
  /// Embedded mode only (local patch): signed stream URL read from the
  /// player page's `_econfig` when the gate variant ships it server-side.
  pub stream_url: Option<String>,
  /// Embedded mode (local patch): async result of `Options.eval_script`,
  /// read from `window.__cfEvalResult`.
  pub eval_result: Option<String>,
  pub status: u16,
  pub protocol: String,
  pub location: Option<String>,
  pub body: String,
  pub cleared: bool,
  pub verdict: Verdict,
  pub fingerprint: Fingerprint,
  pub exit: Option<Exit>,
  pub elapsed: Duration,
  pub state: MachineState,
  pub clearance: Clearance,
  pub script_errors: Vec<String>,
}

impl Outcome {
  pub fn status_line(&self) -> String {
    if self.status == 0 {
      return "no response".into();
    }
    let version = match self.protocol.as_str() {
      "h3" => "HTTP/3",
      "http/1.1" => "HTTP/1.1",
      "http/1.0" => "HTTP/1.0",
      _ => "HTTP/2",
    };
    match &self.location {
      Some(target) if (300..400).contains(&self.status) => {
        let host = url::Url::parse(target).ok().and_then(|url| url.host_str().map(str::to_string)).unwrap_or_else(|| target.clone());
        format!("{version} {} redirect to {host}", self.status)
      }
      _ => format!("{version} {}", self.status),
    }
  }
}
