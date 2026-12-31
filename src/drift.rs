use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug)]
pub struct Battery {
  pub charging: bool,
  pub level: f64,
  pub charging_time: f64,
  pub discharging_time: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Connection {
  pub downlink: f64,
  pub rtt: f64,
  pub effective_type: &'static str,
  pub save_data: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
  seed: u64,
  now: f64,
}

const DAY: f64 = 86400.0;
const FOUR_G_SHARE: f64 = 0.56;
const FOUR_G_DOWNLINK: &[(f64, f64)] = &[(10.0, 0.90), (1.5, 0.03), (1.45, 0.03), (1.6, 0.02), (1.75, 0.02)];
const FOUR_G_RTT: &[(f64, f64)] = &[(50.0, 0.52), (100.0, 0.19), (150.0, 0.12), (0.0, 0.08), (200.0, 0.05), (250.0, 0.03), (300.0, 0.01)];
const THREE_G_DOWNLINK: &[(f64, f64)] = &[(1.4, 0.82), (1.45, 0.11), (1.35, 0.03), (1.3, 0.02), (1.25, 0.01), (1.5, 0.01)];
const THREE_G_RTT: &[(f64, f64)] = &[(300.0, 0.83), (400.0, 0.06), (350.0, 0.03), (450.0, 0.02), (500.0, 0.02), (550.0, 0.01), (600.0, 0.01), (700.0, 0.01), (800.0, 0.01)];
const CHARGING_ESTIMATE_SHARE: f64 = 0.41;
const DISCHARGING_ESTIMATE_SHARE: f64 = 0.94;

pub fn seed() -> u64 {
  crate::session::current().seed
}

pub fn battery() -> Battery {
  crate::session::current().drift.battery()
}

pub fn connection() -> Connection {
  crate::session::current().drift.connection()
}

pub fn storage_quota() -> f64 {
  crate::session::current().drift.storage_quota()
}

fn epoch_seconds() -> f64 {
  SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs_f64()).unwrap_or_default()
}

pub fn profile_seed() -> u64 {
  let mut hash = 0xcbf29ce484222325u64;
  let mut absorb = |text: &str| {
    for byte in text.as_bytes() {
      hash ^= *byte as u64;
      hash = hash.wrapping_mul(0x100000001b3);
    }
  };
  absorb(&crate::machine::name());
  if let Some(profile) = crate::machine::raw("profile.json") {
    absorb(&profile);
  }
  if let Some(gpu) = crate::identity::recorded_gpu() {
    absorb(&gpu);
  }
  hash
}

fn mix(value: u64) -> u64 {
  let mut mixed = value.wrapping_add(0x9e3779b97f4a7c15);
  mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
  mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d049bb133111eb);
  mixed ^ (mixed >> 31)
}

fn quantise(value: f64, step: f64) -> f64 {
  (value / step).round() * step
}

fn pick(table: &[(f64, f64)], draw: f64) -> f64 {
  let total: f64 = table.iter().map(|(_, weight)| weight).sum();
  let mut cursor = draw * total;
  for (value, weight) in table {
    cursor -= weight;
    if cursor <= 0.0 {
      return *value;
    }
  }
  table[0].0
}

impl Sample {
  pub fn new(seed: u64, now: f64) -> Sample {
    Sample { seed, now }
  }

  pub fn now(seed: u64) -> Sample {
    Sample { seed, now: epoch_seconds() }
  }

  fn hash(&self, tag: &str, counter: u64) -> u64 {
    let mut hash = self.seed ^ 0x6a09e667f3bcc908;
    for byte in tag.as_bytes() {
      hash ^= *byte as u64;
      hash = hash.wrapping_mul(0x100000001b3);
    }
    mix(hash ^ mix(counter))
  }

  pub fn draw(&self, tag: &str) -> f64 {
    self.unit(tag, 0)
  }

  fn unit(&self, tag: &str, counter: u64) -> f64 {
    (self.hash(tag, counter) >> 11) as f64 / (1u64 << 53) as f64
  }

  fn between(&self, tag: &str, counter: u64, low: f64, high: f64) -> f64 {
    low + (high - low) * self.unit(tag, counter)
  }

  fn skewed(&self, tag: &str, counter: u64, low: f64, high: f64, exponent: f64) -> f64 {
    low + (high - low) * self.unit(tag, counter).powf(exponent)
  }

  fn block(&self, period_seconds: f64) -> u64 {
    (self.now / period_seconds).floor() as i64 as u64
  }

  fn full_discharge_seconds(&self) -> f64 {
    self.between("battery.life", 0, 8.0, 12.0) * 3600.0
  }

  fn full_charge_seconds(&self) -> f64 {
    self.between("battery.charge", 0, 1.8, 3.5) * 3600.0
  }

  fn reserve_level(&self) -> f64 {
    self.between("battery.reserve", 0, 0.03, 0.25)
  }

  pub fn battery(&self) -> Battery {
    if crate::machine::value("battery").is_none() {
      return Battery { charging: true, level: 1.0, charging_time: 0.0, discharging_time: f64::INFINITY };
    }
    let day = (self.now / DAY).floor();
    let elapsed = self.now - day * DAY;
    let day_index = day as i64 as u64;
    let discharge = self.full_discharge_seconds();
    let charge = self.full_charge_seconds();
    let reserve = self.reserve_level();
    let mut level = 1.0;
    let mut cursor = 0.0;
    let mut plugged = true;
    let mut segment = 0u64;
    while segment < 64 {
      if plugged {
        let span = self.skewed("battery.plugged", day_index * 64 + segment, 2.0, 15.0, 1.1) * 3600.0;
        if cursor + span > elapsed {
          return self.charging_state(level, elapsed - cursor, charge, day_index);
        }
        level = 1.0;
        cursor += span;
      } else {
        let until_reserve = ((level - reserve) * discharge).max(0.0);
        let span = (self.skewed("battery.unplugged", day_index * 64 + segment, 0.3, 8.3, 2.2) * 3600.0).min(until_reserve);
        if cursor + span > elapsed {
          return self.discharging_state(level - (elapsed - cursor) / discharge, discharge, day_index);
        }
        level -= span / discharge;
        cursor += span;
      }
      plugged = !plugged;
      segment += 1;
    }
    self.charging_state(level, 0.0, charge, day_index)
  }

  fn charging_state(&self, start: f64, elapsed: f64, charge: f64, day_index: u64) -> Battery {
    let missing = 1.0 - start;
    let to_full = missing * charge * 1.15;
    let level = if elapsed >= to_full || to_full <= 0.0 { 1.0 } else { 1.0 - missing * (1.0 - elapsed / to_full).powf(1.6) };
    let level = quantise(level.clamp(0.01, 1.0), 0.01);
    let remaining = (to_full - elapsed).max(0.0);
    let charging_time = if level >= 1.0 {
      0.0
    } else if self.unit("battery.estimate", day_index) < CHARGING_ESTIMATE_SHARE {
      quantise(remaining, 60.0)
    } else {
      f64::INFINITY
    };
    Battery { charging: true, level, charging_time, discharging_time: f64::INFINITY }
  }

  fn discharging_state(&self, level: f64, discharge: f64, day_index: u64) -> Battery {
    let level = quantise(level.clamp(0.01, 0.99), 0.01);
    let discharging_time = if self.unit("battery.estimate", day_index) < DISCHARGING_ESTIMATE_SHARE { quantise(level * discharge, 60.0) } else { f64::INFINITY };
    Battery { charging: false, level, charging_time: f64::INFINITY, discharging_time }
  }

  pub fn connection(&self) -> Connection {
    let recorded = crate::machine::value("connection");
    let save_data = recorded.and_then(|connection| connection.get("saveData")).and_then(|value| value.as_bool()).unwrap_or(false);
    if let Some(connection) = recorded.filter(|connection| connection.get("pin").and_then(|value| value.as_bool()).unwrap_or(false)) {
      let downlink = connection.get("downlink").and_then(|value| value.as_f64()).unwrap_or(10.0);
      let rtt = connection.get("rtt").and_then(|value| value.as_f64()).unwrap_or(50.0);
      let effective_type = match connection.get("effectiveType").and_then(|value| value.as_str()).unwrap_or("4g") {
        "slow-2g" => "slow-2g",
        "2g" => "2g",
        "3g" => "3g",
        _ => "4g",
      };
      return Connection { downlink, rtt, effective_type, save_data };
    }
    let four_g = self.unit("connection.cluster", self.block(6.0 * 3600.0)) < FOUR_G_SHARE;
    let quality = self.block(1200.0);
    let (downlink, rtt, effective_type) = if four_g {
      (pick(FOUR_G_DOWNLINK, self.unit("connection.downlink", quality)), pick(FOUR_G_RTT, self.unit("connection.rtt", quality)), "4g")
    } else {
      (pick(THREE_G_DOWNLINK, self.unit("connection.downlink", quality)), pick(THREE_G_RTT, self.unit("connection.rtt", quality)), "3g")
    };
    Connection { downlink, rtt, effective_type, save_data }
  }

  pub fn storage_quota(&self) -> f64 {
    crate::machine::value("storageQuota").and_then(|value| value.as_f64()).unwrap_or(10737418240.0)
  }
}

#[cfg(test)]
mod tests {
  use super::{Sample, DAY};

  const START: f64 = 1_796_000_000.0;

  fn walk(seed: u64, hours: u64, step_minutes: u64) -> Vec<super::Battery> {
    (0..hours * 60 / step_minutes).map(|index| Sample::new(seed, START + (index * step_minutes * 60) as f64).battery()).collect()
  }

  #[test]
  fn battery_spends_most_time_plugged_and_full() {
    let states = walk(0x51ed, 24 * 14, 10);
    let charging = states.iter().filter(|state| state.charging).count() as f64 / states.len() as f64;
    let full = states.iter().filter(|state| state.level >= 1.0).count() as f64 / states.len() as f64;
    assert!(charging > 0.55 && charging < 0.92, "charging share {charging}");
    assert!(full > 0.4 && full < 0.85, "full share {full}");
  }

  #[test]
  fn battery_times_match_chrome_shape() {
    for state in walk(9, 24 * 7, 7) {
      assert!(state.level > 0.0 && state.level <= 1.0);
      if state.charging {
        assert!(state.discharging_time.is_infinite());
        if state.level >= 1.0 {
          assert_eq!(state.charging_time, 0.0);
        } else {
          assert!(state.charging_time.is_infinite() || state.charging_time % 60.0 == 0.0);
        }
      } else {
        assert!(state.charging_time.is_infinite());
        assert!(state.discharging_time.is_infinite() || state.discharging_time % 60.0 == 0.0);
        assert!(state.level < 1.0);
      }
    }
  }

  #[test]
  fn battery_moves_slowly_and_follows_seed() {
    let near = Sample::new(7, START).battery();
    let same = Sample::new(7, START).battery();
    assert_eq!(near.level, same.level);
    assert_eq!(near.charging, same.charging);
    let levels: std::collections::HashSet<i64> = (0..96).map(|index| (Sample::new(7, START + index as f64 * 1800.0).battery().level * 100.0) as i64).collect();
    assert!(levels.len() > 4, "{levels:?}");
    let other: std::collections::HashSet<i64> = (0..96).map(|index| (Sample::new(8, START + index as f64 * 1800.0).battery().level * 100.0) as i64).collect();
    assert_ne!(levels, other);
  }

  #[test]
  fn battery_discharge_stops_at_reserve() {
    let sample = Sample::new(0x1234, START);
    let reserve = sample.reserve_level();
    for index in 0..(7.0 * DAY / 600.0) as u64 {
      let state = Sample::new(0x1234, START + index as f64 * 600.0).battery();
      assert!(state.level >= reserve - 0.02, "level {} reserve {reserve}", state.level);
    }
  }

  #[test]
  fn connection_matches_observed_clusters() {
    let mut seen = std::collections::HashSet::new();
    for index in 0..2000 {
      let connection = Sample::new(0x9f1, START + index as f64 * 600.0).connection();
      match connection.effective_type {
        "4g" => {
          assert!(super::FOUR_G_DOWNLINK.iter().any(|(value, _)| *value == connection.downlink));
          assert!(super::FOUR_G_RTT.iter().any(|(value, _)| *value == connection.rtt));
        }
        _ => {
          assert!(super::THREE_G_DOWNLINK.iter().any(|(value, _)| *value == connection.downlink));
          assert!(super::THREE_G_RTT.iter().any(|(value, _)| *value == connection.rtt));
        }
      }
      seen.insert(connection.effective_type);
    }
    assert_eq!(seen.len(), 2);
  }

  #[test]
  fn quota_is_the_recorded_constant() {
    let first = Sample::new(3, START).storage_quota();
    let later = Sample::new(3, START + 9.0 * DAY).storage_quota();
    assert_eq!(first, 10737418240.0);
    assert_eq!(first, later);
  }
}
