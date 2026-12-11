use crate::http::Transport;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_TUNNEL: &str = "socks5h://127.0.0.1:1080";
pub const DEFAULT_WAIT: Duration = Duration::from_secs(20);
pub const DEFAULT_ROUNDS: usize = 3;

#[derive(Clone)]
pub struct Options {
  pub url: String,
  pub wait: Duration,
  pub machine: Option<PathBuf>,
  pub proxy: Option<String>,
  pub v8_flags: Option<String>,
  pub seed: Option<u64>,
  pub country: Option<String>,
  pub detect_country: bool,
  pub synthetic: bool,
  pub allow_gpu_swap: bool,
  pub embedded: bool,
  /// Embedded mode (local patch): script evaluated in the page realm after
  /// load; its async result is polled from `window.__cfEvalResult`.
  pub eval_script: Option<String>,
  pub transport: Option<Arc<dyn Transport>>,
  pub max_rounds: usize,
  pub request_timeout: Option<Duration>,
  pub document_wait: Option<Duration>,
  pub traffic: Option<Arc<Traffic>>,
  pub cancel: Option<Arc<AtomicBool>>,
}

impl fmt::Debug for Options {
  fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    out.debug_struct("Options")
      .field("url", &self.url)
      .field("wait", &self.wait)
      .field("machine", &self.machine)
      .field("proxy", &self.proxy)
      .field("v8_flags", &self.v8_flags)
      .field("seed", &self.seed)
      .field("country", &self.country)
      .field("detect_country", &self.detect_country)
      .field("synthetic", &self.synthetic)
      .field("allow_gpu_swap", &self.allow_gpu_swap)
      .field("embedded", &self.embedded)
      .field("eval_script", &self.eval_script.as_ref().map(|script| script.len()))
      .field("max_rounds", &self.max_rounds)
      .field("request_timeout", &self.request_timeout)
      .field("document_wait", &self.document_wait)
      .field("traffic", &self.traffic.is_some())
      .field("cancel", &self.cancel.is_some())
      .field("transport", &self.transport.is_some())
      .finish()
  }
}

impl Options {
  pub fn new(url: impl Into<String>) -> Self {
    Options { url: url.into(), wait: DEFAULT_WAIT, machine: None, proxy: None, v8_flags: None, seed: None, country: None, detect_country: false, synthetic: false, allow_gpu_swap: false, embedded: false, eval_script: None, transport: None, max_rounds: DEFAULT_ROUNDS, request_timeout: None, document_wait: None, traffic: None, cancel: None }
  }

  pub fn with_wait(mut self, wait: Duration) -> Self {
    self.wait = wait;
    self
  }

  pub fn with_machine(mut self, directory: impl AsRef<Path>) -> Self {
    self.machine = Some(directory.as_ref().to_path_buf());
    self
  }

  pub fn with_proxy(mut self, proxy: impl Into<String>) -> Self {
    self.proxy = Some(proxy.into());
    self
  }

  pub fn with_tunnel(self) -> Self {
    self.with_proxy(DEFAULT_TUNNEL)
  }

  pub fn with_v8_flags(mut self, flags: impl Into<String>) -> Self {
    self.v8_flags = Some(flags.into());
    self
  }

  pub fn with_seed(mut self, seed: u64) -> Self {
    self.seed = Some(seed);
    self
  }

  pub fn with_country(mut self, country: impl Into<String>) -> Self {
    self.country = Some(country.into());
    self
  }

  pub fn with_detected_country(mut self) -> Self {
    self.detect_country = true;
    self
  }

  pub fn with_synthetic_identity(mut self) -> Self {
    self.synthetic = true;
    self
  }

  pub fn with_max_rounds(mut self, rounds: usize) -> Self {
    self.max_rounds = rounds.max(1);
    self
  }

  /// Any one live request that takes longer than this stops the whole solve: a slow exit fails
  /// fast instead of using the full wait.
  pub fn with_request_timeout(mut self, limit: Duration) -> Self {
    self.request_timeout = Some(limit);
    self
  }

  /// How long the first page request may take before the solve gives up on the exit.
  pub fn with_document_wait(mut self, wait: Duration) -> Self {
    self.document_wait = Some(wait);
    self
  }

  /// Adds this solve's estimated wire bytes to a counter shared across solves.
  pub fn with_traffic(mut self, traffic: Arc<Traffic>) -> Self {
    self.traffic = Some(traffic);
    self
  }

  /// Setting the flag stops the solve at its next checkpoint with `Error::Cancelled`.
  pub fn with_cancel(mut self, flag: Arc<AtomicBool>) -> Self {
    self.cancel = Some(flag);
    self
  }

  pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
    self.transport = Some(transport);
    self
  }

  pub fn with_unsafe_gpu(mut self) -> Self {
    self.synthetic = true;
    self.allow_gpu_swap = true;
    self
  }

  /// Solve an embedded Turnstile widget on a normal page instead of only a
  /// top-level Cloudflare challenge page (local patch, see VENDORED.md).
  pub fn with_embedded(mut self) -> Self {
    self.embedded = true;
    self
  }

  pub fn with_eval_script(mut self, script: impl Into<String>) -> Self {
    self.eval_script = Some(script.into());
    self
  }
}

/// Estimated wire bytes, both directions. Bodies are counted as received (compressed); headers,
/// framing and TLS handshakes are added as fixed estimates.
#[derive(Debug, Default)]
pub struct Traffic {
  up: AtomicU64,
  down: AtomicU64,
}

impl Traffic {
  pub fn add(&self, up: u64, down: u64) {
    self.up.fetch_add(up, Ordering::Relaxed);
    self.down.fetch_add(down, Ordering::Relaxed);
  }

  pub fn up(&self) -> u64 {
    self.up.load(Ordering::Relaxed)
  }

  pub fn down(&self) -> u64 {
    self.down.load(Ordering::Relaxed)
  }

  pub fn total(&self) -> u64 {
    self.up() + self.down()
  }
}
