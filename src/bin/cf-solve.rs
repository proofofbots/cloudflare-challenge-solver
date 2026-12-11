use research_cf::{Error, Options, Outcome, DEFAULT_TUNNEL};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: cf-solve <url> [--wait seconds] [--machine directory] [--proxy url] [--tunnel] [--seed number] [--country code] [--detect-country] [--synthetic] [--unsafe-gpu] [--embedded] [--eval-file path] [--clearance] [--minimal] [--rounds n] [--refresh n] [--repeat n] [--concurrency n] [--v8-flags flags]";

fn number(arguments: &[String], name: &str) -> usize {
  arguments.iter().position(|argument| argument == name).and_then(|index| arguments.get(index + 1)).and_then(|value| value.parse().ok()).unwrap_or(1)
}

fn main() -> ExitCode {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  let clearance = arguments.iter().any(|argument| argument == "--clearance");
  let minimal = arguments.iter().any(|argument| argument == "--minimal");
  let json_mode = arguments.iter().any(|argument| argument == "--json");
  let repeat = number(&arguments, "--repeat");
  let refreshes = arguments.iter().position(|argument| argument == "--refresh").and_then(|index| arguments.get(index + 1)).and_then(|value| value.parse().ok()).unwrap_or(0usize);
  let concurrency = number(&arguments, "--concurrency");
  let options = match parse(&arguments) {
    Ok(options) => options,
    Err(reason) => {
      eprintln!("error {reason}");
      eprintln!("{USAGE}");
      return ExitCode::from(2);
    }
  };
  if repeat > 1 || concurrency > 1 {
    return load(options, repeat.max(1), concurrency.max(1));
  }
  match research_cf::solve(&options) {
    Ok(outcome) => {
      if json_mode {
        println!("{}", serde_json::json!({
          "status": outcome.status,
          "url": outcome.clearance.url,
          "body": outcome.body,
          "cleared": outcome.cleared,
          "user_agent": outcome.clearance.user_agent,
          "cookies": outcome.clearance.cookies.iter().map(|(name, value)| serde_json::json!({"name": name, "value": value})).collect::<Vec<_>>(),
          "exit": outcome.exit.as_ref().map(|exit| serde_json::json!({"address": exit.address, "country": exit.country, "colo": exit.colo})),
          "turnstile_token": outcome.turnstile_token,
          "eval_result": outcome.eval_result,
          "stream_url": outcome.stream_url,
          "captured": outcome.captured.iter().map(|c| serde_json::json!({"method": c.method, "url": c.url, "status": c.status, "body": c.body})).collect::<Vec<_>>(),
        }));
      } else if minimal {
        println!("{}", outcome.status_line());
      } else if clearance {
        for (name, value) in &outcome.clearance.headers {
          println!("{name}: {value}");
        }
      } else {
        print!("{}", outcome.body);
        if !outcome.body.ends_with('\n') {
          println!();
        }
      }
      if !minimal {
        report(&outcome);
      }
      let mut refreshed = true;
      for round in 0..refreshes {
        match research_cf::refresh(&options, &outcome.body) {
          Ok(refresh) => {
            let cookie = refresh.cookie.as_deref().map(|cookie| format!("{}... {} chars", &cookie[..cookie.len().min(24)], cookie.len())).unwrap_or_else(|| "unchanged".into());
            eprintln!("refresh {} in {:.0} ms, clearance {cookie}", round + 1, refresh.elapsed.as_secs_f64() * 1000.0);
            for request in &refresh.posted {
              eprintln!("refresh {} {request}", round + 1);
            }
            refreshed &= refresh.cookie.is_some();
          }
          Err(error) => {
            eprintln!("refresh {} failed: {error}", round + 1);
            refreshed = false;
          }
        }
      }
      if outcome.cleared && refreshed { ExitCode::SUCCESS } else { ExitCode::FAILURE }
    }
    Err(error) => {
      if json_mode {
        eprintln!("{}", serde_json::json!({"error": error.to_string()}));
      } else {
        eprintln!("error {error}");
        if let Error::Unsolved { script_errors, .. } = &error {
          for line in script_errors.iter().take(5) {
            eprintln!("error {}", &line[..line.len().min(400)]);
          }
        }
      }
      ExitCode::FAILURE
    }
  }
}

fn load(options: Options, repeat: usize, concurrency: usize) -> ExitCode {
  let base = options.seed.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|since| since.as_nanos() as u64).unwrap_or(1));
  let jobs: Vec<Options> = (0..repeat).map(|index| options.clone().with_seed(base.wrapping_add(index as u64))).collect();
  let started = Instant::now();
  let results = research_cf::solve_many(jobs, concurrency);
  let wall = started.elapsed().as_secs_f64();
  let mut times: Vec<f64> = Vec::new();
  let mut passed = 0;
  let mut escalated = 0;
  let mut failures: Vec<String> = Vec::new();
  for result in &results {
    match result {
      Ok(outcome) => {
        times.push(outcome.elapsed.as_secs_f64() * 1000.0);
        if outcome.cleared {
          passed += 1;
        }
        if outcome.verdict == research_cf::Verdict::Escalated {
          escalated += 1;
        }
      }
      Err(error) => failures.push(error.to_string()),
    }
  }
  times.sort_by(f64::total_cmp);
  let at = |share: f64| times.get(((times.len() as f64 - 1.0) * share).round() as usize).copied().unwrap_or(0.0);
  eprintln!("{} solves at concurrency {concurrency}: {passed} cleared, {escalated} escalated, {} failed", results.len(), failures.len());
  eprintln!("wall {wall:.1} s, {:.2} solves per second, p50 {:.0} ms, p95 {:.0} ms, max {:.0} ms", results.len() as f64 / wall, at(0.5), at(0.95), at(1.0));
  if let Some(cpu) = cpu_seconds() {
    eprintln!("cpu {cpu:.1} s over {wall:.1} s wall, {:.1} cores busy of {}", cpu / wall, std::thread::available_parallelism().map(|count| count.get()).unwrap_or(0));
  }
  if let Some(peak) = peak_memory() {
    eprintln!("peak resident {peak:.0} MB, {:.0} MB per concurrent solve", peak / concurrency as f64);
  }
  let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
  for failure in failures {
    *seen.entry(failure).or_default() += 1;
  }
  let mut ranked: Vec<(String, usize)> = seen.into_iter().collect();
  ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
  for (reason, count) in ranked.iter().take(5) {
    eprintln!("{count} x {reason}");
  }
  if passed == results.len() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn cpu_seconds() -> Option<f64> {
  let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
  let tail = stat.rsplit_once(')')?.1;
  let fields: Vec<&str> = tail.split_whitespace().collect();
  let user: f64 = fields.get(11)?.parse().ok()?;
  let system: f64 = fields.get(12)?.parse().ok()?;
  Some((user + system) / 100.0)
}

fn peak_memory() -> Option<f64> {
  let status = std::fs::read_to_string("/proc/self/status").ok()?;
  let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
  let kilobytes: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
  Some(kilobytes / 1024.0)
}

fn report(outcome: &Outcome) {
  eprintln!("summary HTTP {} after {:.0} ms, {}", outcome.status, outcome.elapsed.as_secs_f64() * 1000.0, outcome.verdict);
  eprintln!("summary fingerprint {}", outcome.fingerprint);
  eprintln!("summary state {}", outcome.state);
  if let Some(exit) = &outcome.exit {
    eprintln!("summary exit {exit}");
  }
  let names: Vec<&str> = outcome.clearance.cookies.iter().map(|(name, _)| name.as_str()).collect();
  if !names.is_empty() {
    eprintln!("summary cookies {}", names.join(", "));
  }
  if !outcome.script_errors.is_empty() {
    eprintln!("summary script errors {}", outcome.script_errors.len());
  }
  if let Some(token) = &outcome.turnstile_token {
    eprintln!("summary turnstile_token {}... {} chars", &token[..token.len().min(24)], token.len());
  }
  if let Some(stream_url) = &outcome.stream_url {
    eprintln!("summary stream_url {}... {} chars", &stream_url[..stream_url.len().min(24)], stream_url.len());
  }
  if !outcome.captured.is_empty() {
    eprintln!("summary captured {} responses: {}", outcome.captured.len(), outcome.captured.iter().map(|c| format!("{} {} -> {}", c.method, &c.url[..c.url.len().min(80)], c.status)).collect::<Vec<_>>().join(" | "));
  }
}

fn parse(arguments: &[String]) -> Result<Options, String> {
  let mut url: Option<String> = None;
  let mut wait: Option<Duration> = None;
  let mut machine: Option<String> = None;
  let mut proxy: Option<String> = None;
  let mut v8_flags: Option<String> = None;
  let mut seed: Option<u64> = None;
  let mut rounds: Option<usize> = None;
  let mut country: Option<String> = None;
  let mut detect_country = false;
  let mut synthetic = false;
  let mut unsafe_gpu = false;
  let mut embedded = false;
  let mut eval_file: Option<String> = None;
  let mut index = 0;
  while index < arguments.len() {
    let argument = arguments[index].as_str();
    match argument {
      "--wait" | "--machine" | "--proxy" | "--v8-flags" | "--seed" | "--country" | "--rounds" | "--refresh" | "--eval-file" => {
        let value = arguments.get(index + 1).cloned().ok_or_else(|| format!("{argument} needs a value"))?;
        match argument {
          "--wait" => wait = Some(Duration::from_secs_f64(value.parse().map_err(|_| "--wait needs seconds".to_string())?)),
          "--machine" => machine = Some(value),
          "--proxy" => proxy = Some(value),
          "--seed" => seed = Some(value.parse().map_err(|_| "--seed needs a number".to_string())?),
          "--rounds" => rounds = Some(value.parse().map_err(|_| "--rounds needs a number".to_string())?),
          "--refresh" => {}
          "--eval-file" => eval_file = Some(value),
          "--country" => country = Some(value),
          _ => v8_flags = Some(value),
        }
        index += 2;
      }
      "--tunnel" => {
        proxy = Some(DEFAULT_TUNNEL.to_string());
        index += 1;
      }
      "--detect-country" => {
        detect_country = true;
        index += 1;
      }
      "--clearance" | "--minimal" | "--json" => {
        index += 1;
      }
      "--embedded" => {
        embedded = true;
        index += 1;
      }
      "--repeat" | "--concurrency" => {
        index += 2;
      }
      "--synthetic" => {
        synthetic = true;
        index += 1;
      }
      "--unsafe-gpu" => {
        unsafe_gpu = true;
        index += 1;
      }
      "--help" | "-h" => return Err("help".into()),
      _ if argument.starts_with('-') => return Err(format!("unknown flag {argument}")),
      _ => {
        if url.replace(argument.to_string()).is_some() {
          return Err(format!("unexpected argument {argument}"));
        }
        index += 1;
      }
    }
  }
  let mut options = Options::new(url.ok_or("missing url")?);
  if let Some(wait) = wait {
    options = options.with_wait(wait);
  }
  if let Some(machine) = machine {
    options = options.with_machine(machine);
  }
  if let Some(proxy) = proxy {
    options = options.with_proxy(proxy);
  }
  if let Some(flags) = v8_flags {
    options = options.with_v8_flags(flags);
  }
  if let Some(seed) = seed {
    options = options.with_seed(seed);
  }
  if let Some(rounds) = rounds {
    options = options.with_max_rounds(rounds);
  }
  if let Some(country) = country {
    options = options.with_country(country);
  }
  if detect_country {
    options = options.with_detected_country();
  }
  if embedded {
    options = options.with_embedded();
  }
  if let Some(path) = &eval_file {
    let content = std::fs::read_to_string(path).map_err(|error| format!("--eval-file: {error}"))?;
    options = options.with_eval_script(content);
  }
  if unsafe_gpu {
    options = options.with_unsafe_gpu();
  } else if synthetic {
    options = options.with_synthetic_identity();
  }
  Ok(options)
}
