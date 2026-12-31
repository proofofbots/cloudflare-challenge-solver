use crate::dom::{NodeData, NodeId, Ns};
use crate::host::dom;
use crate::impls::css::{Declarations, RuleKind, RULES};
use std::cell::RefCell;
use std::collections::HashMap;

#[allow(dead_code)]
struct Recorded {
  properties: Vec<String>,
  values: Vec<(String, String)>,
  by_camel: HashMap<String, usize>,
}

fn recorded() -> &'static Recorded {
  crate::machine::memo(crate::machine::Slot::CssValues, || {
    let value: serde_json::Value = serde_json::from_value(crate::machine::file("computed-style-chrome-158.json")).unwrap_or_default();
    let properties = value["properties"].as_array().map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let values: Vec<(String, String)> = value["values"].as_array().map(|items| items.iter().filter_map(|item| Some((item[0].as_str()?.to_string(), item[1].as_str()?.to_string()))).collect()).unwrap_or_default();
    let by_camel = values.iter().enumerate().map(|(index, (name, _))| (name.clone(), index)).collect();
    Recorded { properties, values, by_camel }
  })
}

const FONT_LONGHANDS: [&str; 7] = ["font-style", "font-variant", "font-weight", "font-stretch", "font-size", "line-height", "font-family"];

fn font_longhands(value: &str) -> Option<Vec<(&'static str, String)>> {
  let mut style = "normal".to_string();
  let mut variant = "normal".to_string();
  let mut weight = "normal".to_string();
  let words: Vec<&str> = value.split_whitespace().collect();
  let mut index = 0;
  while index < words.len() {
    let word = words[index].to_ascii_lowercase();
    match word.as_str() {
      "italic" | "oblique" => style = word,
      "small-caps" => variant = word,
      "bold" | "bolder" | "lighter" | "100" | "200" | "300" | "400" | "500" | "600" | "700" | "800" | "900" => weight = if word == "bold" { "700".into() } else { word },
      "normal" => {}
      _ => break,
    }
    index += 1;
  }
  let size_part = words.get(index)?;
  let (size, line_height) = match size_part.split_once('/') {
    Some((size, line)) => (size.to_string(), line.to_string()),
    None => (size_part.to_string(), "normal".to_string()),
  };
  let family = words[index + 1..].join(" ");
  if family.is_empty() {
    return None;
  }
  Some(vec![("font-style", style), ("font-variant", variant), ("font-weight", weight), ("font-stretch", "normal".into()), ("font-size", size), ("line-height", line_height), ("font-family", family)])
}

pub fn expand(declarations: Declarations) -> Declarations {
  let has_border_longhand = declarations.items.iter().any(|(name, _, _)| matches!(name.as_str(), "border-width" | "border-style" | "border-color"));
  let has_border_width = declarations.items.iter().any(|(name, _, _)| name == "border-width");
  let mut items: Vec<(String, String, bool)> = Vec::new();
  for (name, value, important) in declarations.items {
    let value = normalize_value(&name, &value).unwrap_or(value);
    if name == "border" && has_border_longhand {
      let (style, width, color) = border_parts(&value);
      items.push(("border-style".to_string(), style.unwrap_or_else(|| "none".to_string()), important));
      items.push(("border-color".to_string(), color.unwrap_or_else(|| "currentcolor".to_string()), important));
      items.push(("border-image".to_string(), "none".to_string(), important));
      if !has_border_width {
        items.push(("border-width".to_string(), width.unwrap_or_else(|| "medium".to_string()), important));
      }
      continue;
    }
    if name == "font" {
      if let Some(longhands) = font_longhands(&value) {
        items.retain(|(existing, _, _)| !FONT_LONGHANDS.contains(&existing.as_str()) && existing != "font");
        items.push((name, value, important));
        for (longhand, longhand_value) in longhands {
          items.push((longhand.to_string(), longhand_value, important));
        }
        continue;
      }
    }
    items.push((name, value, important));
  }
  Declarations { items }
}

pub fn longhands(_name: &str) -> Vec<&'static str> {
  Vec::new()
}

fn is_length_property(name: &str) -> bool {
  matches!(name, "left" | "top" | "right" | "bottom" | "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "font-size" | "letter-spacing" | "word-spacing" | "text-indent" | "gap" | "row-gap" | "column-gap" | "outline-width" | "outline-offset" | "inset" | "border-radius" | "border-width" | "border-spacing" | "margin" | "padding")
    || name.starts_with("margin-")
    || name.starts_with("padding-")
    || name.starts_with("inset-")
    || (name.starts_with("border-") && (name.ends_with("-width") || name.ends_with("-radius")))
}

fn leading_zero(value: &str) -> String {
  let chars: Vec<char> = value.chars().collect();
  let mut out = String::with_capacity(value.len() + 2);
  for (index, character) in chars.iter().enumerate() {
    let previous = if index > 0 { Some(chars[index - 1]) } else { None };
    let next_is_digit = chars.get(index + 1).map(|next| next.is_ascii_digit()).unwrap_or(false);
    if *character == '.' && next_is_digit && !previous.map(|previous| previous.is_ascii_alphanumeric()).unwrap_or(false) {
      out.push('0');
    }
    out.push(*character);
  }
  out
}

const COLOR_PROPERTIES: &[&str] = &["color", "background-color", "border-top-color", "border-right-color", "border-bottom-color", "border-left-color", "outline-color", "text-decoration-color", "caret-color", "column-rule-color", "text-emphasis-color", "-webkit-text-fill-color", "-webkit-text-stroke-color", "lighting-color", "flood-color", "stop-color"];
const CSS_WIDE: &[&str] = &["inherit", "initial", "unset", "revert", "revert-layer"];
const SYSTEM_COLORS: &[(&str, [f64; 4])] = &[
  ("accentcolor", [0.0, 117.0, 255.0, 1.0]),
  ("accentcolortext", [255.0, 255.0, 255.0, 1.0]),
  ("activetext", [255.0, 0.0, 0.0, 1.0]),
  ("buttonborder", [0.0, 0.0, 0.0, 1.0]),
  ("buttonface", [239.0, 239.0, 239.0, 1.0]),
  ("buttontext", [0.0, 0.0, 0.0, 1.0]),
  ("canvas", [255.0, 255.0, 255.0, 1.0]),
  ("canvastext", [0.0, 0.0, 0.0, 1.0]),
  ("field", [255.0, 255.0, 255.0, 1.0]),
  ("fieldtext", [0.0, 0.0, 0.0, 1.0]),
  ("graytext", [128.0, 128.0, 128.0, 1.0]),
  ("highlight", [128.0, 188.0, 254.0, 0.6]),
  ("highlighttext", [0.0, 0.0, 0.0, 1.0]),
  ("linktext", [0.0, 0.0, 238.0, 1.0]),
  ("mark", [255.0, 255.0, 0.0, 1.0]),
  ("marktext", [0.0, 0.0, 0.0, 1.0]),
  ("selecteditem", [179.0, 215.0, 255.0, 1.0]),
  ("selecteditemtext", [0.0, 0.0, 0.0, 1.0]),
  ("visitedtext", [85.0, 26.0, 139.0, 1.0]),
  ("activeborder", [0.0, 0.0, 0.0, 1.0]),
  ("activecaption", [255.0, 255.0, 255.0, 1.0]),
  ("appworkspace", [255.0, 255.0, 255.0, 1.0]),
  ("background", [255.0, 255.0, 255.0, 1.0]),
  ("buttonhighlight", [239.0, 239.0, 239.0, 1.0]),
  ("buttonshadow", [239.0, 239.0, 239.0, 1.0]),
  ("captiontext", [0.0, 0.0, 0.0, 1.0]),
  ("inactiveborder", [0.0, 0.0, 0.0, 1.0]),
  ("inactivecaption", [255.0, 255.0, 255.0, 1.0]),
  ("inactivecaptiontext", [128.0, 128.0, 128.0, 1.0]),
  ("infobackground", [255.0, 255.0, 255.0, 1.0]),
  ("infotext", [0.0, 0.0, 0.0, 1.0]),
  ("menu", [255.0, 255.0, 255.0, 1.0]),
  ("menutext", [0.0, 0.0, 0.0, 1.0]),
  ("scrollbar", [255.0, 255.0, 255.0, 1.0]),
  ("threeddarkshadow", [0.0, 0.0, 0.0, 1.0]),
  ("threedface", [239.0, 239.0, 239.0, 1.0]),
  ("threedhighlight", [0.0, 0.0, 0.0, 1.0]),
  ("threedlightshadow", [0.0, 0.0, 0.0, 1.0]),
  ("threedshadow", [0.0, 0.0, 0.0, 1.0]),
  ("window", [255.0, 255.0, 255.0, 1.0]),
  ("windowframe", [0.0, 0.0, 0.0, 1.0]),
  ("windowtext", [0.0, 0.0, 0.0, 1.0]),
  ("-webkit-link", [0.0, 0.0, 238.0, 1.0]),
  ("-webkit-activelink", [255.0, 0.0, 0.0, 1.0]),
];

fn is_color_property(name: &str) -> bool {
  COLOR_PROPERTIES.contains(&name)
}

fn resolve_color(value: &str) -> Option<[f64; 4]> {
  let lower = value.trim().to_ascii_lowercase();
  if let Some((_, color)) = SYSTEM_COLORS.iter().find(|(name, _)| *name == lower) {
    return Some(*color);
  }
  crate::impls::canvas::parse_color(&lower).or_else(|| hsl_color(&lower))
}

fn number_text(value: f64) -> String {
  if value.fract() == 0.0 { format!("{}", value as i64) } else { format!("{}", (value * 1000.0).round() / 1000.0) }
}

fn alpha_text(alpha: f64) -> String {
  let byte = (alpha * 255.0).round();
  let two = (byte / 255.0 * 100.0).round() / 100.0;
  if (two * 255.0).round() == byte {
    number_text(two)
  } else {
    number_text((byte / 255.0 * 1000.0).round() / 1000.0)
  }
}

fn hsl_color(text: &str) -> Option<[f64; 4]> {
  let inner = text.strip_prefix("hsla(").or_else(|| text.strip_prefix("hsl("))?.strip_suffix(')')?;
  let parts: Vec<&str> = inner.split(|character: char| character == ',' || character == '/' || character.is_whitespace()).filter(|part| !part.is_empty()).collect();
  if parts.len() < 3 {
    return None;
  }
  let hue = parts[0].trim_end_matches("deg").parse::<f64>().ok()?.rem_euclid(360.0) / 360.0;
  let saturation = parts[1].strip_suffix('%')?.parse::<f64>().ok()?.clamp(0.0, 100.0) / 100.0;
  let lightness = parts[2].strip_suffix('%')?.parse::<f64>().ok()?.clamp(0.0, 100.0) / 100.0;
  let alpha = match parts.get(3) {
    Some(part) => match part.strip_suffix('%') {
      Some(percent) => percent.parse::<f64>().ok()? / 100.0,
      None => part.parse::<f64>().ok()?,
    }
    .clamp(0.0, 1.0),
    None => 1.0,
  };
  let high = if lightness <= 0.5 { lightness * (saturation + 1.0) } else { lightness + saturation - lightness * saturation };
  let low = lightness * 2.0 - high;
  let channel = |offset: f64| {
    let mut h = hue + offset;
    if h < 0.0 {
      h += 1.0;
    }
    if h > 1.0 {
      h -= 1.0;
    }
    let value = if h * 6.0 < 1.0 { low + (high - low) * h * 6.0 } else if h * 2.0 < 1.0 { high } else if h * 3.0 < 2.0 { low + (high - low) * (2.0 / 3.0 - h) * 6.0 } else { low };
    (value * 255.0).round()
  };
  Some([channel(1.0 / 3.0), channel(0.0), channel(-1.0 / 3.0), alpha])
}

fn rgb_text(color: [f64; 4]) -> String {
  let [red, green, blue, alpha] = color;
  if alpha >= 1.0 {
    format!("rgb({}, {}, {})", number_text(red), number_text(green), number_text(blue))
  } else {
    format!("rgba({}, {}, {}, {})", number_text(red), number_text(green), number_text(blue), alpha_text(alpha))
  }
}

fn normalize_color(value: &str) -> Option<String> {
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) || lower == "currentcolor" || lower.contains("var(") {
    return Some(lower);
  }
  let is_keyword = lower.chars().all(|character| character.is_ascii_alphabetic() || character == '-');
  match resolve_color(&lower) {
    Some(_) if is_keyword => Some(lower),
    Some(color) if lower.starts_with('#') || lower.starts_with("rgb") || lower.starts_with("hsl") => Some(rgb_text(color)),
    Some(_) => Some(value.to_string()),
    None if is_keyword => None,
    None => Some(value.to_string()),
  }
}

fn computed_color(value: &str, current: &str) -> String {
  let lower = value.trim().to_ascii_lowercase();
  if lower == "currentcolor" || CSS_WIDE.contains(&lower.as_str()) {
    return current.to_string();
  }
  resolve_color(&lower).map(rgb_text).unwrap_or_else(|| value.to_string())
}

fn collapse_whitespace(value: &str) -> String {
  value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn hex_rgb(token: &str) -> Option<String> {
  let digits = token.strip_prefix('#')?;
  if !digits.chars().all(|character| character.is_ascii_hexdigit()) {
    return None;
  }
  let (red, green, blue, alpha) = match digits.len() {
    3 | 4 => {
      let parse = |index: usize| u8::from_str_radix(&digits[index..index + 1].repeat(2), 16).ok();
      (parse(0), parse(1), parse(2), if digits.len() == 4 { parse(3) } else { Some(255) })
    }
    6 | 8 => {
      let parse = |index: usize| u8::from_str_radix(&digits[index..index + 2], 16).ok();
      (parse(0), parse(2), parse(4), if digits.len() == 8 { parse(6) } else { Some(255) })
    }
    _ => return None,
  };
  let (Some(red), Some(green), Some(blue), Some(alpha)) = (red, green, blue, alpha) else { return None };
  Some(rgb_text([red as f64, green as f64, blue as f64, alpha as f64 / 255.0]))
}

fn replace_hex_colors(value: &str) -> String {
  let chars: Vec<char> = value.chars().collect();
  let mut out = String::with_capacity(value.len() + 16);
  let mut index = 0;
  let mut quote: Option<char> = None;
  while index < chars.len() {
    let character = chars[index];
    if let Some(active) = quote {
      out.push(character);
      if character == active && chars.get(index.wrapping_sub(1)) != Some(&'\\') {
        quote = None;
      }
      index += 1;
      continue;
    }
    if character == '"' || character == '\'' {
      quote = Some(character);
      out.push(character);
      index += 1;
      continue;
    }
    let rest: String = chars[index..].iter().take(4).collect();
    if rest.eq_ignore_ascii_case("url(") {
      let mut end = index + 4;
      let mut depth = 1usize;
      while end < chars.len() && depth > 0 {
        match chars[end] {
          '(' => depth += 1,
          ')' => depth -= 1,
          _ => {}
        }
        end += 1;
      }
      out.extend(&chars[index..end]);
      index = end;
      continue;
    }
    if character == '#' {
      let mut end = index + 1;
      while end < chars.len() && chars[end].is_ascii_hexdigit() && end - index <= 8 {
        end += 1;
      }
      let digits = end - index - 1;
      let boundary = chars.get(end).is_none_or(|next| !(next.is_ascii_alphanumeric() || *next == '-' || *next == '_'));
      let token: String = chars[index..end].iter().collect();
      if boundary && matches!(digits, 3 | 4 | 6 | 8) {
        if let Some(rgb) = hex_rgb(&token) {
          out.push_str(&rgb);
          index = end;
          continue;
        }
      }
    }
    out.push(character);
    index += 1;
  }
  out
}

fn format_commas(value: &str) -> String {
  let chars: Vec<char> = value.chars().collect();
  let mut out = String::with_capacity(value.len() + 8);
  let mut index = 0;
  let mut quote: Option<char> = None;
  while index < chars.len() {
    let character = chars[index];
    if let Some(active) = quote {
      out.push(character);
      if character == active && chars.get(index.wrapping_sub(1)) != Some(&'\\') {
        quote = None;
      }
      index += 1;
      continue;
    }
    if character == '"' || character == '\'' {
      quote = Some(character);
      out.push(character);
      index += 1;
      continue;
    }
    let rest: String = chars[index..].iter().take(4).collect();
    if rest.eq_ignore_ascii_case("url(") {
      let mut end = index + 4;
      let mut depth = 1usize;
      while end < chars.len() && depth > 0 {
        match chars[end] {
          '(' => depth += 1,
          ')' => depth -= 1,
          _ => {}
        }
        end += 1;
      }
      out.extend(&chars[index..end]);
      index = end;
      continue;
    }
    if character == ',' {
      while out.ends_with(' ') {
        out.pop();
      }
      out.push(',');
      out.push(' ');
      index += 1;
      while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
      }
      continue;
    }
    out.push(character);
    index += 1;
  }
  out
}

fn split_top_level(value: &str, separator: char) -> Vec<String> {
  let mut parts = Vec::new();
  let mut current = String::new();
  let mut depth = 0usize;
  let mut quote: Option<char> = None;
  let chars: Vec<char> = value.chars().collect();
  for (index, character) in chars.iter().enumerate() {
    if let Some(active) = quote {
      current.push(*character);
      if *character == active && chars.get(index.wrapping_sub(1)) != Some(&'\\') {
        quote = None;
      }
      continue;
    }
    match *character {
      '"' | '\'' => {
        quote = Some(*character);
        current.push(*character);
      }
      '(' => {
        depth += 1;
        current.push(*character);
      }
      ')' => {
        depth = depth.saturating_sub(1);
        current.push(*character);
      }
      _ if *character == separator && depth == 0 => {
        parts.push(current.trim().to_string());
        current.clear();
      }
      _ => current.push(*character),
    }
  }
  parts.push(current.trim().to_string());
  parts.retain(|part| !part.is_empty());
  parts
}

fn split_words(value: &str) -> Vec<String> {
  let mut words = Vec::new();
  let mut current = String::new();
  let mut depth = 0usize;
  let mut quote: Option<char> = None;
  let chars: Vec<char> = value.chars().collect();
  for (index, character) in chars.iter().enumerate() {
    if let Some(active) = quote {
      current.push(*character);
      if *character == active && chars.get(index.wrapping_sub(1)) != Some(&'\\') {
        quote = None;
      }
      continue;
    }
    match *character {
      '"' | '\'' => {
        quote = Some(*character);
        current.push(*character);
      }
      '(' => {
        depth += 1;
        current.push(*character);
      }
      ')' => {
        depth = depth.saturating_sub(1);
        current.push(*character);
      }
      _ if character.is_whitespace() && depth == 0 => {
        if !current.is_empty() {
          words.push(std::mem::take(&mut current));
        }
      }
      _ => current.push(*character),
    }
  }
  if !current.is_empty() {
    words.push(current);
  }
  words
}

fn is_time(token: &str) -> bool {
  let lower = token.to_ascii_lowercase();
  let digits = lower.strip_suffix("ms").or_else(|| lower.strip_suffix('s'));
  digits.map(|digits| !digits.is_empty() && digits.parse::<f64>().is_ok()).unwrap_or(false)
}

fn is_timing(token: &str) -> bool {
  let lower = token.to_ascii_lowercase();
  matches!(lower.as_str(), "ease" | "linear" | "ease-in" | "ease-out" | "ease-in-out" | "step-start" | "step-end") || lower.starts_with("cubic-bezier(") || lower.starts_with("steps(") || lower.starts_with("linear(")
}

fn normalize_animation_single(value: &str) -> Option<String> {
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) {
    return Some(lower);
  }
  let tokens = split_words(value);
  if tokens.is_empty() {
    return None;
  }
  if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("none") {
    return Some("auto ease 0s 1 normal none running none".to_string());
  }
  let mut duration = None;
  let mut timing = None;
  let mut delay = None;
  let mut iteration = None;
  let mut direction = None;
  let mut fill = None;
  let mut play = None;
  let mut name = None;
  for token in tokens {
    let lower = token.to_ascii_lowercase();
    if is_time(&lower) {
      if duration.is_none() {
        duration = Some(token);
      } else if delay.is_none() {
        delay = Some(token);
      }
    } else if is_timing(&lower) {
      timing = Some(format_commas(&token));
    } else if lower == "infinite" || lower.parse::<f64>().is_ok() {
      iteration = Some(token);
    } else if matches!(lower.as_str(), "normal" | "reverse" | "alternate" | "alternate-reverse") {
      direction = Some(lower);
    } else if matches!(lower.as_str(), "forwards" | "backwards" | "both") {
      fill = Some(lower);
    } else if lower == "none" && name.is_some() {
      fill = Some(lower);
    } else if matches!(lower.as_str(), "running" | "paused") {
      play = Some(lower);
    } else if lower == "auto" && duration.is_none() {
      duration = Some(lower);
    } else {
      name = Some(token);
    }
  }
  Some(format!(
    "{} {} {} {} {} {} {} {}",
    duration.unwrap_or_else(|| "auto".into()),
    timing.unwrap_or_else(|| "ease".into()),
    delay.unwrap_or_else(|| "0s".into()),
    iteration.unwrap_or_else(|| "1".into()),
    direction.unwrap_or_else(|| "normal".into()),
    fill.unwrap_or_else(|| "none".into()),
    play.unwrap_or_else(|| "running".into()),
    name.unwrap_or_else(|| "none".into()),
  ))
}

fn normalize_animation(value: &str) -> Option<String> {
  let parts = split_top_level(value, ',');
  if parts.len() <= 1 {
    return normalize_animation_single(value);
  }
  let mut out = Vec::new();
  for part in parts {
    out.push(normalize_animation_single(&part)?);
  }
  Some(out.join(", "))
}

fn normalize_transition_single(value: &str) -> Option<String> {
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) || lower == "none" {
    return Some(lower);
  }
  let tokens = split_words(value);
  if tokens.is_empty() {
    return None;
  }
  let mut property = None;
  let mut duration = None;
  let mut timing = None;
  let mut delay = None;
  for token in tokens {
    let lower = token.to_ascii_lowercase();
    if is_time(&lower) {
      if duration.is_none() {
        duration = Some(token);
      } else if delay.is_none() {
        delay = Some(token);
      }
    } else if is_timing(&lower) {
      timing = Some(format_commas(&token));
    } else if lower == "allow-discrete" || lower == "normal" {
      // transition-behavior values are appended after delay
    } else {
      property = Some(token);
    }
  }
  let mut out = Vec::new();
  if let Some(property) = property.filter(|property| !property.eq_ignore_ascii_case("all")) {
    out.push(property);
  }
  if let Some(duration) = duration {
    out.push(duration);
  }
  if let Some(timing) = timing.filter(|timing| !timing.eq_ignore_ascii_case("ease")) {
    out.push(timing);
  }
  if let Some(delay) = delay.filter(|delay| !matches!(delay.to_ascii_lowercase().as_str(), "0s" | "0ms")) {
    out.push(delay);
  }
  if out.is_empty() {
    out.push("all".to_string());
  }
  Some(out.join(" "))
}

fn normalize_transition(value: &str) -> Option<String> {
  let parts = split_top_level(value, ',');
  if parts.len() <= 1 {
    return normalize_transition_single(value);
  }
  let mut out = Vec::new();
  for part in parts {
    out.push(normalize_transition_single(&part)?);
  }
  Some(out.join(", "))
}

fn is_zero_length(token: &str) -> bool {
  token == "0" || token == "+0" || token == "-0"
}

fn normalize_box_shadow(value: &str) -> Option<String> {
  if value.eq_ignore_ascii_case("none") || CSS_WIDE.contains(&value.to_ascii_lowercase().as_str()) {
    return Some(value.to_ascii_lowercase());
  }
  let parts = split_top_level(value, ',');
  let mut out = Vec::new();
  for part in parts {
    let tokens = split_words(&part);
    let mut color = None;
    let mut inset = false;
    let mut lengths = Vec::new();
    for token in tokens {
      let lower = token.to_ascii_lowercase();
      let is_color = lower.starts_with('#')
        || lower.starts_with("rgb")
        || lower.starts_with("hsl")
        || lower.starts_with("color(")
        || lower == "currentcolor"
        || lower == "transparent"
        || (lower.chars().all(|character| character.is_ascii_alphabetic() || character == '-') && resolve_color(&lower).is_some());
      if lower == "inset" {
        inset = true;
      } else if is_color {
        color = Some(normalize_color(&token).unwrap_or(token));
      } else if is_zero_length(&token) {
        lengths.push("0px".to_string());
      } else {
        lengths.push(token);
      }
    }
    let mut values = Vec::new();
    if let Some(color) = color {
      values.push(color);
    }
    values.extend(lengths);
    if inset {
      values.push("inset".to_string());
    }
    out.push(values.join(" "));
  }
  Some(out.join(", "))
}

const BORDER_STYLES: &[&str] = &["none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset", "outset", "auto"];
const BORDER_WIDTHS: &[&str] = &["thin", "medium", "thick"];

fn looks_like_width(token: &str) -> bool {
  let lower = token.to_ascii_lowercase();
  BORDER_WIDTHS.contains(&lower.as_str())
    || lower.chars().next().is_some_and(|character| character.is_ascii_digit() || character == '.')
    || lower.starts_with("calc(")
}

fn normalize_outline(value: &str) -> Option<String> {
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) || lower == "none" {
    return Some(lower);
  }
  let tokens = split_words(value);
  if tokens.len() < 2 {
    return Some(value.to_string());
  }
  let mut style = None;
  let mut width = None;
  let mut color = None;
  for token in tokens {
    let lower = token.to_ascii_lowercase();
    if BORDER_STYLES.contains(&lower.as_str()) && style.is_none() {
      style = Some(lower);
    } else if looks_like_width(&token) && width.is_none() {
      width = Some(if is_zero_length(&token) { "0px".to_string() } else { token });
    } else {
      color = Some(normalize_color(&token).unwrap_or(token));
    }
  }
  let mut out = Vec::new();
  if let Some(color) = color {
    out.push(color);
  }
  if let Some(style) = style {
    out.push(style);
  }
  if let Some(width) = width {
    out.push(width);
  }
  Some(out.join(" "))
}

fn normalize_transform_function(token: &str) -> String {
  let Some(open) = token.find('(') else { return token.to_string() };
  if !token.ends_with(')') {
    return token.to_string();
  }
  let name = &token[..open];
  let lower_name = name.to_ascii_lowercase();
  let inner = &token[open + 1..token.len() - 1];
  let args: Vec<String> = inner.split(',').map(|arg| arg.trim().to_string()).collect();
  let length_function = matches!(lower_name.as_str(), "translate" | "translatex" | "translatey" | "translatez" | "translate3d" | "perspective");
  let angle_function = matches!(lower_name.as_str(), "rotate" | "rotatex" | "rotatey" | "rotatez" | "skew" | "skewx" | "skewy");
  let normalized: Vec<String> = args
    .into_iter()
    .enumerate()
    .map(|(index, arg)| {
      if length_function && is_zero_length(&arg) {
        return "0px".to_string();
      }
      if angle_function && is_zero_length(&arg) {
        return "0deg".to_string();
      }
      if lower_name == "rotate3d" && index == 3 && is_zero_length(&arg) {
        return "0deg".to_string();
      }
      arg
    })
    .collect();
  format!("{name}({})", normalized.join(", "))
}

fn normalize_transform(value: &str) -> Option<String> {
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) {
    return Some(lower);
  }
  Some(split_words(value).into_iter().map(|token| normalize_transform_function(&token)).collect::<Vec<_>>().join(" "))
}

fn normalize_transform_origin(value: &str) -> Option<String> {
  let tokens = split_words(value);
  if tokens.is_empty() {
    return Some(value.to_string());
  }
  let zero = |token: String| if is_zero_length(&token) { "0px".to_string() } else { token };
  if tokens.len() == 1 {
    let token = tokens[0].to_ascii_lowercase();
    return Some(match token.as_str() {
      "left" | "right" => format!("{token} center"),
      "top" | "bottom" => format!("center {token}"),
      "center" => "center center".to_string(),
      _ => format!("{} center", zero(tokens[0].clone())),
    });
  }
  Some(tokens.into_iter().map(zero).collect::<Vec<_>>().join(" "))
}

fn normalize_grid_area(value: &str) -> Option<String> {
  Some(value.split('/').map(str::trim).collect::<Vec<_>>().join(" / "))
}

fn normalize_flex_flow(value: &str) -> Option<String> {
  let mut tokens: Vec<String> = split_words(value).into_iter().filter(|token| !token.eq_ignore_ascii_case("nowrap")).collect();
  if tokens.is_empty() {
    tokens.push("row".to_string());
  }
  Some(tokens.join(" "))
}

fn border_parts(value: &str) -> (Option<String>, Option<String>, Option<String>) {
  let mut style = None;
  let mut width = None;
  let mut color = None;
  for token in split_words(value) {
    let lower = token.to_ascii_lowercase();
    if BORDER_STYLES.contains(&lower.as_str()) && style.is_none() {
      style = Some(lower);
    } else if looks_like_width(&token) && width.is_none() {
      width = Some(if is_zero_length(&token) { "0px".to_string() } else { token });
    } else {
      color = Some(normalize_color(&token).unwrap_or(token));
    }
  }
  (style, width, color)
}

pub fn normalize_value(name: &str, value: &str) -> Option<String> {
  let collapsed = leading_zero(&collapse_whitespace(value));
  if is_color_property(name) {
    return normalize_color(&collapsed);
  }
  let value = replace_hex_colors(&collapsed);
  let value = format_commas(&value);
  let normalized = match name {
    "animation" => normalize_animation(&value),
    "transition" => normalize_transition(&value),
    "box-shadow" => normalize_box_shadow(&value),
    "outline" => normalize_outline(&value),
    "transform" => normalize_transform(&value),
    "transform-origin" => normalize_transform_origin(&value),
    "grid-area" => normalize_grid_area(&value),
    "flex-flow" => normalize_flex_flow(&value),
    _ if is_length_property(name) => {
      let parts: Vec<String> = split_words(&value).into_iter().map(|part| if is_zero_length(&part) { "0px".to_string() } else { part }).collect();
      Some(parts.join(" "))
    }
    _ => Some(value),
  };
  normalized
}

pub fn property_value(declarations: &Declarations, name: &str) -> String {
  declarations.items.iter().find(|(existing, _, _)| existing == name).map(|(_, value, _)| value.clone()).unwrap_or_default()
}

pub fn serialize_block(declarations: &Declarations) -> String {
  let has_font = declarations.items.iter().any(|(name, _, _)| name == "font");
  declarations.items.iter().filter(|(name, _, _)| !(has_font && FONT_LONGHANDS.contains(&name.as_str()))).map(|(name, value, important)| format!("{name}: {value}{};", if *important { " !important" } else { "" })).collect::<Vec<_>>().join(" ")
}

fn default_display(local: &str, ns: Ns) -> &'static str {
  if ns != Ns::Html {
    return "inline";
  }
  match local {
    "head" | "script" | "style" | "title" | "meta" | "link" | "template" | "noscript" | "base" | "datalist" | "param" | "area" | "map" => "none",
    "html" | "body" | "div" | "p" | "form" | "section" | "article" | "aside" | "nav" | "header" | "footer" | "main" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "dl" | "dd" | "dt" | "pre" | "blockquote" | "figure" | "figcaption" | "hr" | "address" | "fieldset" | "legend" | "details" | "dialog" | "menu" | "center" | "hgroup" | "search" | "picture" => "block",
    "li" | "summary" => if local == "li" { "list-item" } else { "block" },
    "table" => "table",
    "tr" => "table-row",
    "td" | "th" => "table-cell",
    "thead" => "table-header-group",
    "tbody" => "table-row-group",
    "tfoot" => "table-footer-group",
    "caption" => "table-caption",
    "col" => "table-column",
    "colgroup" => "table-column-group",
    "input" | "button" | "select" | "textarea" | "meter" | "progress" => "inline-block",
    "ruby" => "ruby",
    "rt" => "ruby-text",
    _ => "inline",
  }
}

fn declared_values(node: NodeId) -> HashMap<String, String> {
  let mut values = HashMap::new();
  let doc = dom(|dom| dom.node(node).doc);
  let mut sheets = crate::impls::css::document_sheets(doc);
  let shadow_styles: Vec<NodeId> = dom(|dom| {
    let root = dom.root(node);
    if matches!(dom.node(root).data, NodeData::ShadowRoot { .. }) { dom.descendants(root).into_iter().filter(|id| dom.node(*id).is_html("style")).collect() } else { Vec::new() }
  });
  sheets.extend(shadow_styles.into_iter().filter_map(crate::impls::css::sheet_for));
  for sheet in sheets {
    let rules = crate::impls::css::SHEETS.with(|sheets| sheets.borrow()[sheet].rules.clone());
    let mut stack = rules;
    let mut ordered = Vec::new();
    while !stack.is_empty() {
      let rule = stack.remove(0);
      let kind = RULES.with(|rules| rules.borrow()[rule].kind.clone());
      match kind {
        RuleKind::Style { selector, declarations } => ordered.push((selector, declarations)),
        RuleKind::Media { condition, children } if media_matches(&condition) => {
          for (index, child) in children.into_iter().enumerate() {
            stack.insert(index, child);
          }
        }
        _ => {}
      }
    }
    for (selector, declarations) in ordered {
      let Some(list) = crate::selectors::parse(&selector) else { continue };
      if dom(|dom| crate::selectors::matches(dom, &list, node, None)) {
        for (name, value, _) in declarations.items {
          values.insert(name, value);
        }
      }
    }
  }
  if let Some(style) = dom(|dom| dom.attr(node, "style").map(str::to_string)) {
    for (name, value, _) in crate::impls::css::parse_declarations(&style).items {
      values.insert(name, value);
    }
  }
  values
}

thread_local! {
  static CACHE: RefCell<HashMap<(NodeId, Option<String>), (u64, Declarations)>> = RefCell::new(HashMap::new());
}

pub fn has_browsing_context(node: NodeId) -> bool {
  let realm = dom(|dom| {
    let doc = dom.node(node).doc;
    match &dom.node(doc).data {
      NodeData::Document(data) => data.realm,
      _ => None,
    }
  });
  realm.map(|realm| crate::host::with(|host| !host.realms[realm as usize].closed)).unwrap_or(false)
}

pub fn computed(node: NodeId, pseudo: Option<&str>) -> Declarations {
  let version = dom(|dom| dom.version);
  let key = (node, pseudo.map(str::to_string));
  if let Some(cached) = CACHE.with(|cache| cache.borrow().get(&key).filter(|(cached, _)| *cached == version).map(|(_, declarations)| declarations.clone())) {
    return cached;
  }
  let recorded = recorded();
  let (local, ns, is_body, connected) = dom(|dom| match &dom.node(node).data {
    NodeData::Element(element) => (element.local.clone(), element.ns, element.ns == Ns::Html && element.local == "body", dom.in_flat_tree(node)),
    _ => (String::new(), Ns::Html, false, false),
  });
  if !has_browsing_context(node) {
    let declarations = Declarations { items: Vec::new() };
    CACHE.with(|cache| cache.borrow_mut().insert(key, (version, declarations.clone())));
    return declarations;
  }
  let declared = if connected { declared_values(node) } else { HashMap::new() };
  let mut items = Vec::with_capacity(recorded.values.len());
  for (name, initial) in &recorded.values {
    let dashed = crate::impls::css::camel_to_dashed(name);
    let value = if !connected {
      String::new()
    } else if let Some(value) = declared.get(&dashed) {
      value.clone()
    } else if name == "display" {
      default_display(&local, ns).to_string()
    } else if !is_body && name.starts_with("margin") && initial == "8px" {
      "0px".to_string()
    } else {
      initial.clone()
    };
    items.push((dashed, value, false));
  }
  if connected {
    let current = items.iter().find(|(name, _, _)| name == "color").map(|(_, value, _)| computed_color(value, "rgb(0, 0, 0)")).unwrap_or_else(|| "rgb(0, 0, 0)".into());
    for (name, value, _) in items.iter_mut() {
      if is_color_property(name) {
        *value = computed_color(value, &current);
      }
    }
  }
  let declarations = Declarations { items };
  CACHE.with(|cache| cache.borrow_mut().insert(key, (version, declarations.clone())));
  declarations
}

pub fn computed_property_names() -> &'static [String] {
  &recorded().properties
}

const PREFERENCES: [(&str, &str); 19] = [
  ("prefers-color-scheme", "light"),
  ("forced-colors", "none"),
  ("prefers-contrast", "no-preference"),
  ("prefers-reduced-motion", "no-preference"),
  ("inverted-colors", "none"),
  ("prefers-reduced-data", "no-preference"),
  ("prefers-reduced-transparency", "no-preference"),
  ("hover", "hover"),
  ("any-hover", "hover"),
  ("pointer", "fine"),
  ("any-pointer", "fine"),
  ("display-mode", "browser"),
  ("color-gamut", "srgb"),
  ("dynamic-range", "standard"),
  ("video-dynamic-range", "standard"),
  ("scripting", "enabled"),
  ("update", "fast"),
  ("overflow-block", "scroll"),
  ("overflow-inline", "scroll"),
];

const RANGED: [(&str, &[&str]); 3] = [("color-gamut", &["srgb", "p3", "rec2020"]), ("dynamic-range", &["standard", "high"]), ("video-dynamic-range", &["standard", "high"])];

fn preference(name: &str) -> Option<&'static str> {
  crate::machine::value("mediaFeatures").and_then(|features| features.get(name)).and_then(|value| value.as_str()).or_else(|| PREFERENCES.iter().find(|(key, _)| *key == name).map(|(_, value)| *value))
}

fn length_in_pixels(text: &str) -> Option<f64> {
  let split = text.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(text.len());
  let number: f64 = text[..split].parse().ok()?;
  let factor = match &text[split..] {
    "" | "px" => 1.0,
    "em" | "rem" => 16.0,
    "pt" => 96.0 / 72.0,
    "cm" => 96.0 / 2.54,
    "mm" => 96.0 / 25.4,
    "in" => 96.0,
    _ => return None,
  };
  Some(number * factor)
}

fn resolution_in_dppx(text: &str) -> Option<f64> {
  let split = text.find(|c: char| c.is_ascii_alphabetic())?;
  let number: f64 = text[..split].parse().ok()?;
  let factor = match &text[split..] {
    "dppx" | "x" => 1.0,
    "dpi" => 1.0 / 96.0,
    "dpcm" => 2.54 / 96.0,
    _ => return None,
  };
  Some(number * factor)
}

fn compare(actual: f64, wanted: Option<f64>, bound: &str) -> bool {
  let Some(wanted) = wanted.filter(|value| !value.is_nan()) else { return false };
  match bound {
    "min" => actual >= wanted,
    "max" => actual <= wanted,
    _ => (actual - wanted).abs() < 1e-9,
  }
}

fn feature_matches(expression: &str) -> bool {
  let profile = crate::impls::navigator::profile();
  let width = crate::machine::window("innerWidth", 1366.0);
  let height = crate::machine::window("innerHeight", 757.0);
  let pixel_ratio = crate::machine::window("devicePixelRatio", 1.0);
  for (operator, bound) in [("<=", "max"), (">=", "min"), ("<", "below"), (">", "above")] {
    if let Some((left, right)) = expression.split_once(operator) {
      let actual = match left.trim() {
        "width" => width,
        "height" => height,
        _ => return false,
      };
      let Some(wanted) = length_in_pixels(right.trim()) else { return false };
      return match bound {
        "max" => actual <= wanted,
        "min" => actual >= wanted,
        "below" => actual < wanted,
        _ => actual > wanted,
      };
    }
  }
  let (raw_name, value) = match expression.split_once(':') {
    Some((name, value)) => (name.trim(), Some(value.trim())),
    None => (expression.trim(), None),
  };
  let (bound, name) = if let Some(name) = raw_name.strip_prefix("min-") { ("min", name) } else if let Some(name) = raw_name.strip_prefix("max-") { ("max", name) } else { ("exact", raw_name) };
  if matches!(name, "resolution" | "-webkit-device-pixel-ratio" | "device-pixel-ratio") {
    let Some(value) = value else { return true };
    return compare(pixel_ratio, if name == "resolution" { resolution_in_dppx(value) } else { value.parse().ok() }, bound);
  }
  let numeric = match name {
    "width" => Some(width),
    "height" => Some(height),
    "device-width" => Some(profile.screen[0]),
    "device-height" => Some(profile.screen[1]),
    "color" => Some(profile.screen[4] / 3.0),
    "monochrome" | "color-index" => Some(0.0),
    _ => None,
  };
  if let Some(actual) = numeric {
    let Some(value) = value else { return actual != 0.0 };
    return compare(actual, if matches!(name, "color" | "monochrome" | "color-index") { value.parse().ok() } else { length_in_pixels(value) }, bound);
  }
  if name == "orientation" {
    return value.is_none_or(|value| value == if width >= height { "landscape" } else { "portrait" });
  }
  if matches!(name, "aspect-ratio" | "device-aspect-ratio") {
    let mut parts = value.unwrap_or("").split('/').map(|part| part.trim().parse::<f64>().unwrap_or(f64::NAN));
    let left = parts.next().unwrap_or(f64::NAN);
    let right = parts.next().unwrap_or(1.0);
    return compare(width / height, Some(left / right), bound);
  }
  if name == "grid" {
    return value == Some("0");
  }
  if let Some(value) = value {
    if let Some(exact) = crate::machine::value("mediaFeatures").and_then(|features| features.get(format!("{name}: {value}").as_str())).and_then(|value| value.as_bool()) {
      return exact;
    }
  }
  let Some(preference) = preference(name) else { return false };
  let Some(value) = value else { return preference != "none" && preference != "no-preference" };
  if let Some((_, levels)) = RANGED.iter().find(|(key, _)| *key == name) {
    let rank = |level: &str| levels.iter().position(|candidate| *candidate == level);
    return matches!((rank(value), rank(preference)), (Some(wanted), Some(actual)) if wanted <= actual);
  }
  preference == value
}

fn condition_matches(condition: &str) -> bool {
  for (index, part) in condition.split(" and ").enumerate() {
    let token = part.trim();
    if let Some(inner) = token.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')) {
      if !feature_matches(inner) {
        return false;
      }
    } else if index == 0 {
      let kind = token.trim_start_matches("only ").trim();
      if kind != "all" && kind != "screen" {
        return false;
      }
    } else {
      return false;
    }
  }
  true
}

pub fn media_matches(query: &str) -> bool {
  let query = query.trim().to_ascii_lowercase();
  if query.is_empty() {
    return true;
  }
  query.split(',').any(|alternative| {
    let text = alternative.trim();
    if text.is_empty() {
      return false;
    }
    match text.strip_prefix("not ") {
      Some(rest) => !condition_matches(rest),
      None => condition_matches(text),
    }
  })
}

pub fn custom_property(node: NodeId, name: &str) -> String {
  let mut current = Some(node);
  while let Some(id) = current {
    if !has_browsing_context(id) || !dom(|dom| dom.in_flat_tree(id)) {
      return String::new();
    }
    if let Some(value) = declared_values(id).get(name) {
      return value.trim().to_string();
    }
    current = dom(|dom| match dom.node(id).parent {
      Some(parent) => match dom.node(parent).data {
        NodeData::ShadowRoot { host, .. } => Some(host),
        NodeData::Element(_) => Some(parent),
        _ => None,
      },
      None => None,
    });
  }
  String::new()
}

const DISPLAY_VALUES: &[&str] = &[
  "block", "inline", "inline-block", "none", "flex", "inline-flex", "grid", "inline-grid", "grid-lanes", "inline-grid-lanes", "flow", "flow-root", "contents", "list-item", "table", "inline-table", "table-row", "table-cell", "table-row-group", "table-header-group", "table-footer-group",
  "table-column", "table-column-group", "table-caption", "ruby", "ruby-text", "math", "-webkit-box", "-webkit-inline-box", "-webkit-flex", "-webkit-inline-flex",
];

pub fn supports(property: &str, value: &str) -> bool {
  let name = property.trim().to_ascii_lowercase();
  let value = value.trim();
  if name.starts_with("--") {
    return name.len() > 2;
  }
  if value.is_empty() || !crate::impls::css::is_known_property(&name) {
    return false;
  }
  let lower = value.to_ascii_lowercase();
  if CSS_WIDE.contains(&lower.as_str()) || lower.contains("var(") {
    return true;
  }
  if name == "display" {
    return lower.split_whitespace().all(|part| DISPLAY_VALUES.contains(&part) || matches!(part, "inline" | "block"));
  }
  if is_color_property(&name) {
    return normalize_color(value).is_some();
  }
  true
}

fn split_condition<'a>(condition: &'a str, word: &str) -> Option<Vec<&'a str>> {
  let lower = condition.to_ascii_lowercase();
  let bytes = lower.as_bytes();
  let needle = format!(" {word} ");
  let (mut depth, mut start, mut index, mut parts) = (0i32, 0usize, 0usize, Vec::new());
  while index < bytes.len() {
    match bytes[index] {
      b'(' => depth += 1,
      b')' => depth -= 1,
      b' ' if depth == 0 && lower[index..].starts_with(&needle) => {
        parts.push(condition[start..index].trim());
        index += needle.len();
        start = index;
        continue;
      }
      _ => {}
    }
    index += 1;
  }
  if parts.is_empty() {
    return None;
  }
  parts.push(condition[start..].trim());
  Some(parts)
}

pub fn supports_condition(condition: &str) -> bool {
  let condition = condition.trim();
  if let Some(parts) = split_condition(condition, "and") {
    return parts.into_iter().all(supports_condition);
  }
  if let Some(parts) = split_condition(condition, "or") {
    return parts.into_iter().any(supports_condition);
  }
  let lower = condition.to_ascii_lowercase();
  if lower.starts_with("not ") {
    return !supports_condition(&condition[4..]);
  }
  if let Some(selector) = lower.strip_prefix("selector(").and_then(|rest| rest.strip_suffix(')')) {
    return crate::selectors::parse(selector).is_some();
  }
  let inner = condition.strip_prefix('(').and_then(|rest| rest.strip_suffix(')')).unwrap_or(condition).trim();
  if inner.starts_with('(') || inner.to_ascii_lowercase().starts_with("not ") {
    return supports_condition(inner);
  }
  inner.split_once(':').is_some_and(|(name, value)| supports(name, value))
}
