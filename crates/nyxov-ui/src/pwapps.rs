//! The apps that play sound now, and the audio track each one goes to.
//!
//! On Linux the UI runs `pw-dump` (part of PipeWire) and reads its JSON; on
//! Windows it reads the WASAPI audio sessions. Either way the list works
//! before the daemon runs (first launch). The track comes from the
//! same classifier as the daemon (`nyxov_audio::classify`).

#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

use crate::i18n::{t, tf};
use nyxov_audio::{NodeInfo, NodeKind, RoutingRules, Track, classify};
use serde_json::Value;

/// Where an app goes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Route {
    /// A track from the rules.
    Track(Track),
    /// Focus-dependent routing (legacy).
    Focus,
}

impl Route {
    pub fn label(&self) -> &str {
        match self {
            Self::Track(t) => t.title(),
            Self::Focus => t("Game when in focus"),
        }
    }
}

/// One app that plays sound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioApp {
    pub name: String,
    /// The process binary, as PipeWire reports it.
    pub binary: Option<String>,
    pub route: Route,
}

/// Read the app output streams from `pw-dump` JSON. One entry for each
/// app name, sorted by name.
pub fn parse(json: &str, split: bool) -> Result<Vec<AudioApp>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| tf("cannot read pw-dump: {0}", &[&e]))?;
    let mut nodes = Vec::new();
    for obj in v.as_array().into_iter().flatten() {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        let text = |k: &str| props.get(k).and_then(Value::as_str).map(str::to_string);
        if text("media.class").as_deref() != Some("Stream/Output/Audio") {
            continue;
        }
        nodes.push(NodeInfo {
            id: obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32,
            serial: props
                .get("object.serial")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            node_name: text("node.name").unwrap_or_default(),
            kind: NodeKind::AppOutput,
            app_name: text("application.name"),
            binary: text("application.process.binary"),
        });
    }
    Ok(apps_of(nodes, split))
}

/// The apps of these app output nodes and the track each goes to. One
/// entry for each app name, sorted by name.
fn apps_of(nodes: Vec<NodeInfo>, split: bool) -> Vec<AudioApp> {
    let rules = RoutingRules {
        split,
        ..RoutingRules::default()
    };
    let mut apps: Vec<AudioApp> = Vec::new();
    for node in nodes {
        let Some(name) = node
            .app_name
            .clone()
            .or_else(|| node.binary.clone())
            .filter(|n| !n.trim().is_empty())
        else {
            continue;
        };
        if apps.iter().any(|a| a.name == name) {
            continue;
        }
        let unfocused = classify(&node, &rules, None);
        let focus = node.binary.as_deref().or(node.app_name.as_deref());
        let focused = classify(&node, &rules, focus);
        let route = match (unfocused, focused) {
            (Some(a), Some(b)) if a != b => Route::Focus,
            (Some(t), _) => Route::Track(t),
            (None, _) => continue,
        };
        apps.push(AudioApp {
            name,
            binary: node.binary.clone(),
            route,
        });
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// One audio input source (microphone) from PipeWire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSource {
    pub id: u32,
    /// PipeWire `node.name`.
    pub name: String,
    /// Human-readable label (`node.description`, `node.nick`, or `node.name`).
    pub description: String,
    pub is_default: bool,
}

/// Read input microphone sources (`Audio/Source` and `Audio/Source/Virtual`)
/// from `pw-dump` JSON, marking the current default source.
pub fn parse_sources(json: &str) -> Result<Vec<AudioSource>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| tf("cannot read pw-dump: {0}", &[&e]))?;
    let mut default_name: Option<String> = None;
    for obj in v.as_array().into_iter().flatten() {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Metadata") {
            continue;
        }
        for entry in obj
            .get("metadata")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if entry.get("key").and_then(Value::as_str) == Some("default.audio.source")
                && let Some(name) = entry.pointer("/value/name").and_then(Value::as_str)
            {
                default_name = Some(name.to_string());
            }
        }
    }
    let mut sources: Vec<AudioSource> = Vec::new();
    for obj in v.as_array().into_iter().flatten() {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            continue;
        }
        let Some(props) = obj.pointer("/info/props") else {
            continue;
        };
        let text = |k: &str| props.get(k).and_then(Value::as_str).map(str::to_string);
        if !matches!(
            text("media.class").as_deref(),
            Some("Audio/Source" | "Audio/Source/Virtual")
        ) {
            continue;
        }
        let Some(name) = text("node.name").filter(|n| !n.trim().is_empty()) else {
            continue;
        };
        let id = obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
        let description = text("node.description")
            .or_else(|| text("node.nick"))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| name.clone());
        let is_default = default_name.as_deref() == Some(name.as_str());
        sources.push(AudioSource {
            id,
            name,
            description,
            is_default,
        });
    }
    sources.sort_by_key(|s| s.description.to_lowercase());
    Ok(sources)
}

/// Run `pw-dump` and read both app audio streams and microphone sources.
#[cfg(target_os = "linux")]
pub fn detect_all(split: bool) -> Result<(Vec<AudioApp>, Vec<AudioSource>), String> {
    let out = Command::new("pw-dump")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| {
            tf(
                "cannot run pw-dump ({0}). Install the PipeWire tools",
                &[&e],
            )
        })?;
    if !out.status.success() {
        return Err(t("Cannot reach PipeWire. Check that PipeWire is running").into());
    }
    let json = String::from_utf8_lossy(&out.stdout);
    let apps = parse(&json, split)?;
    let sources = parse_sources(&json)?;
    Ok((apps, sources))
}

/// Read the apps with an audio session (WASAPI) and the default
/// microphone, the one the Mic track records.
#[cfg(target_os = "windows")]
pub fn detect_all(split: bool) -> Result<(Vec<AudioApp>, Vec<AudioSource>), String> {
    let apps = apps_of(nyxov_audio::playing_apps(), split);
    let mic = nyxov_audio::default_mic_name().map(|description| AudioSource {
        id: 0,
        name: "default".into(),
        description,
        is_default: true,
    });
    Ok((apps, mic.into_iter().collect()))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn detect_all(_split: bool) -> Result<(Vec<AudioApp>, Vec<AudioSource>), String> {
    Ok((Vec::new(), Vec::new()))
}

/// Switch the system default microphone so `nyxov-daemon` captures it on the
/// `Mic` track. Uses `wpctl set-default <id>` with a `pactl` fallback.
#[cfg(target_os = "linux")]
pub fn set_default_source(source: &AudioSource) -> Result<(), String> {
    if let Ok(status) = Command::new("wpctl")
        .args(["set-default", &source.id.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        && status.success()
    {
        return Ok(());
    }
    let status = Command::new("pactl")
        .args(["set-default-source", &source.name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| tf("Cannot switch microphone (need wpctl or pactl): {0}", &[&e]))?;
    if status.success() {
        Ok(())
    } else {
        Err(t("Cannot switch microphone. Change it in your system sound settings.").into())
    }
}

#[cfg(not(target_os = "linux"))]
pub fn set_default_source(_source: &AudioSource) -> Result<(), String> {
    Ok(())
}

/// Read the apps that play sound now. An error says what to do.
pub fn detect(split: bool) -> Result<Vec<AudioApp>, String> {
    detect_all(split).map(|(apps, _)| apps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u32, class: &str, name: &str, binary: &str) -> String {
        format!(
            r#"{{"id":{id},"type":"PipeWire:Interface:Node","info":{{"props":{{
            "media.class":"{class}","object.serial":{id},"application.name":"{name}",
            "application.process.binary":"{binary}"}}}}}}"#
        )
    }

    #[test]
    fn reads_apps_and_routes_them() {
        let json = format!(
            "[{},{},{},{},{},{{\"id\":0,\"type\":\"PipeWire:Interface:Core\"}}]",
            node(40, "Stream/Output/Audio", "Firefox", "firefox"),
            node(41, "Stream/Output/Audio", "WEBRTC VoiceEngine", "Discord"),
            node(42, "Stream/Output/Audio", "Counter-Strike 2", "cs2"),
            node(43, "Stream/Output/Audio", "Firefox", "firefox"),
            node(44, "Audio/Source", "mic", "mic"),
        );
        let apps = parse(&json, true).unwrap();
        let got: Vec<(&str, &Route)> = apps.iter().map(|a| (a.name.as_str(), &a.route)).collect();
        assert_eq!(
            got,
            [
                (
                    "Counter-Strike 2",
                    &Route::Track(Track::App("Counter-Strike 2".into()))
                ),
                ("Firefox", &Route::Track(Track::App("Firefox".into()))),
                (
                    "WEBRTC VoiceEngine",
                    &Route::Track(Track::App("Discord".into()))
                ),
            ]
        );
        // Without the split every app goes to Desktop.
        let apps = parse(&json, false).unwrap();
        assert!(apps.iter().all(|a| a.route == Route::Track(Track::Desktop)));
    }

    #[test]
    fn bad_json_is_an_error() {
        assert!(parse("not json", true).is_err());
        assert_eq!(parse("[]", true).unwrap(), []);
        assert!(parse_sources("not json").is_err());
        assert_eq!(parse_sources("[]").unwrap(), []);
    }

    #[test]
    fn parses_microphone_sources_and_default() {
        let json = r#"[
            {"id": 10, "type": "PipeWire:Interface:Metadata", "metadata": [
                {"key": "default.audio.source", "value": {"name": "alsa_input.usb-mic"}}
            ]},
            {"id": 44, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Audio/Source",
                "node.name": "alsa_input.usb-mic",
                "node.description": "USB Condenser Mic"
            }}},
            {"id": 45, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Audio/Source/Virtual",
                "node.name": "rnnoise_source",
                "node.nick": "Noise Cancelled Mic"
            }}},
            {"id": 46, "type": "PipeWire:Interface:Node", "info": {"props": {
                "media.class": "Audio/Sink",
                "node.name": "alsa_output.speakers"
            }}}
        ]"#;
        let sources = parse_sources(json).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].description, "Noise Cancelled Mic");
        assert!(!sources[0].is_default);
        assert_eq!(sources[1].id, 44);
        assert_eq!(sources[1].description, "USB Condenser Mic");
        assert!(sources[1].is_default);
    }
}
