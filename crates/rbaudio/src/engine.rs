//! `IConfig`: the engine configuration (volume groups from the policy volume tables) and the surround sound config.
//!
//! `AudioHalEngineConfig` is what `Config::getEngineConfig` of the reference HAL builds from the audio policy XML
//! (`AudioPolicyConfigXmlConverter::getAidlEngineConfig`): one volume group per legacy stream type, with one
//! curve per device category, from the `<volumes>` of `audio_policy_volumes.xml` plus the references of
//! `default_volume_tables.xml`. The product strategies stay empty: "It is allowed for the HAL to return an empty list of
//! strategies" (`EngineBase::loadAudioPolicyEngineConfig`), the engine then uses its built-in ones.

use std::collections::BTreeMap;
use std::path::Path;

use crate::types::*;
use crate::xml;

/// `AUDIO_STREAM_PUBLIC_CNT`: the streams from this one on are internal, they get fixed index ranges.
const AUDIO_STREAM_PUBLIC_CNT: usize = 12;

/// The legacy stream names in `ap_xsd::Stream` order.
const STREAMS: [&str; 15] = [
    "AUDIO_STREAM_VOICE_CALL",
    "AUDIO_STREAM_SYSTEM",
    "AUDIO_STREAM_RING",
    "AUDIO_STREAM_MUSIC",
    "AUDIO_STREAM_ALARM",
    "AUDIO_STREAM_NOTIFICATION",
    "AUDIO_STREAM_BLUETOOTH_SCO",
    "AUDIO_STREAM_ENFORCED_AUDIBLE",
    "AUDIO_STREAM_DTMF",
    "AUDIO_STREAM_TTS",
    "AUDIO_STREAM_ACCESSIBILITY",
    "AUDIO_STREAM_ASSISTANT",
    "AUDIO_STREAM_REROUTING",
    "AUDIO_STREAM_PATCH",
    "AUDIO_STREAM_CALL_ASSISTANT",
];

fn device_category(s: &str) -> Option<i8> {
    Some(match s {
        "DEVICE_CATEGORY_HEADSET" => 0,
        "DEVICE_CATEGORY_SPEAKER" => 1,
        "DEVICE_CATEGORY_EARPIECE" => 2,
        "DEVICE_CATEGORY_EXT_MEDIA" => 3,
        "DEVICE_CATEGORY_HEARING_AID" => 4,
        _ => return None,
    })
}

fn parse_points(n: &xml::Node) -> Result<Vec<CurvePoint>, String> {
    n.children_named("point")
        .map(|p| {
            let (i, a) = p.text.split_once(',').ok_or_else(|| format!("bad curve point {:?}", p.text))?;
            Ok(CurvePoint {
                index: i.trim().parse::<i8>().map_err(|e| format!("bad index {i}: {e}"))?,
                attenuation_mb: a.trim().parse::<i32>().map_err(|e| format!("bad attenuation {a}: {e}"))?,
            })
        })
        .collect()
}

/// Builds the engine config from the XML of one or more `<volumes>` documents (a `ref` may point to a reference
/// of any of them).
pub fn engine_config_from_xml(docs: &[&str]) -> Result<AudioHalEngineConfig, String> {
    let roots: Vec<xml::Node> = docs.iter().map(|d| xml::parse(d).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
    let mut refs: BTreeMap<String, Vec<CurvePoint>> = BTreeMap::new();
    for r in &roots {
        for reference in r.children_named("reference") {
            let name = reference.attr("name").ok_or("reference without a name")?;
            refs.insert(name.to_string(), parse_points(reference)?);
        }
    }
    // stream index -> curves, keeping the file order within a stream
    let mut groups: BTreeMap<usize, Vec<AudioHalVolumeCurve>> = BTreeMap::new();
    for r in &roots {
        for v in r.children_named("volume") {
            let stream = v.attr("stream").ok_or("volume without a stream")?;
            let Some(si) = STREAMS.iter().position(|s| *s == stream) else { continue };
            let Some(cat) = v.attr("deviceCategory").and_then(device_category) else { continue };
            let points = match v.attr("ref") {
                Some(rf) => refs.get(rf).cloned().ok_or_else(|| format!("unknown volume curve reference {rf}"))?,
                None => parse_points(v)?,
            };
            groups.entry(si).or_default().push(AudioHalVolumeCurve { device_category: cat, curve_points: points });
        }
    }
    let volume_groups = groups
        .into_iter()
        .map(|(si, curves)| {
            let internal = si >= AUDIO_STREAM_PUBLIC_CNT;
            AudioHalVolumeGroup {
                name: STREAMS[si].to_string(),
                // public streams: the index range is decided by the audio service; internal ones have fixed ones
                min_index: if internal { 0 } else { -1 },
                max_index: if internal { 100 } else { -1 },
                volume_curves: curves,
            }
        })
        .collect();
    Ok(AudioHalEngineConfig { default_product_strategy_id: -1, product_strategies: vec![], volume_groups })
}

/// The built-in policy volume tables (copies of the AOSP `audio_policy_volumes.xml` / `default_volume_tables.xml`).
pub const DEFAULT_VOLUMES_XML: &str = include_str!("../config/audio_policy_volumes.xml");
pub const DEFAULT_VOLUME_TABLES_XML: &str = include_str!("../config/default_volume_tables.xml");

pub fn default_engine_config() -> AudioHalEngineConfig {
    engine_config_from_xml(&[DEFAULT_VOLUMES_XML, DEFAULT_VOLUME_TABLES_XML]).expect("the built-in tables are valid")
}

/// Reads `audio_policy_volumes.xml` and `default_volume_tables.xml` from `dir` (what `/vendor/etc` holds), falling
/// back to the built-in tables when they are missing or invalid.
pub fn load_engine_config(dir: &Path) -> AudioHalEngineConfig {
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).ok();
    if let (Some(v), Some(t)) = (read("audio_policy_volumes.xml"), read("default_volume_tables.xml")) {
        if let Ok(c) = engine_config_from_xml(&[&v, &t]) {
            if !c.volume_groups.is_empty() {
                return c;
            }
        }
    }
    default_engine_config()
}

/// `AudioPolicyConfigXmlConverter::getDefaultSurroundSoundConfig`: "a config similar to the one used by the framework by default".
pub fn default_surround_sound_config() -> SurroundSoundConfig {
    let simple = |e: &str| SurroundFormatFamily { primary_format: AudioFormatDescription::encoded(e), sub_formats: vec![] };
    SurroundSoundConfig {
        format_families: vec![
            simple("audio/ac3"),
            simple("audio/eac3"),
            simple("audio/vnd.dts"),
            simple("audio/vnd.dts.hd"),
            simple("audio/vnd.dts.hd;profile=dtsma"),
            simple("audio/vnd.dts.uhd;profile=p1"),
            simple("audio/vnd.dts.uhd;profile=p2"),
            simple("audio/vnd.dolby.mlp"),
            simple("audio/eac3-joc"),
            SurroundFormatFamily {
                primary_format: AudioFormatDescription::encoded("audio/mp4a.40.02"),
                sub_formats: ["audio/mp4a.40.05", "audio/mp4a.40.29", "audio/mp4a.40.39", "audio/mp4a.40.42"]
                    .iter()
                    .map(|e| AudioFormatDescription::encoded(e))
                    .collect(),
            },
            simple("audio/ac4"),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_a_group_per_stream_with_five_curves() {
        let c = default_engine_config();
        assert_eq!(c.default_product_strategy_id, -1);
        assert!(c.product_strategies.is_empty());
        let names: Vec<&str> = c.volume_groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "AUDIO_STREAM_VOICE_CALL",
                "AUDIO_STREAM_SYSTEM",
                "AUDIO_STREAM_RING",
                "AUDIO_STREAM_MUSIC",
                "AUDIO_STREAM_ALARM",
                "AUDIO_STREAM_NOTIFICATION",
                "AUDIO_STREAM_BLUETOOTH_SCO",
                "AUDIO_STREAM_ENFORCED_AUDIBLE",
                "AUDIO_STREAM_DTMF",
                "AUDIO_STREAM_TTS",
                "AUDIO_STREAM_ACCESSIBILITY",
                "AUDIO_STREAM_ASSISTANT",
                "AUDIO_STREAM_REROUTING",
                "AUDIO_STREAM_PATCH",
            ]
        );
        for g in &c.volume_groups {
            assert_eq!(g.volume_curves.len(), 5, "{}", g.name);
            let cats: Vec<i8> = g.volume_curves.iter().map(|c| c.device_category).collect();
            assert_eq!(cats, vec![0, 1, 2, 3, 4], "{}", g.name);
        }
        // internal streams have a fixed range, public ones defer to the audio service
        let music = c.volume_groups.iter().find(|g| g.name == "AUDIO_STREAM_MUSIC").unwrap();
        assert_eq!((music.min_index, music.max_index), (-1, -1));
        let patch = c.volume_groups.iter().find(|g| g.name == "AUDIO_STREAM_PATCH").unwrap();
        assert_eq!((patch.min_index, patch.max_index), (0, 100));
        // MUSIC / SPEAKER = DEFAULT_DEVICE_CATEGORY_SPEAKER_VOLUME_CURVE (a reference): 1,-5800 20,-4000 60,-1700 100,0
        let speaker = &music.volume_curves[1];
        assert_eq!(
            speaker.curve_points,
            vec![
                CurvePoint { index: 1, attenuation_mb: -5800 },
                CurvePoint { index: 20, attenuation_mb: -4000 },
                CurvePoint { index: 60, attenuation_mb: -1700 },
                CurvePoint { index: 100, attenuation_mb: 0 }
            ]
        );
        // VOICE_CALL / HEADSET is an inline curve
        let vc = &c.volume_groups[0].volume_curves[0];
        assert_eq!(vc.curve_points[0], CurvePoint { index: 0, attenuation_mb: -4200 });
        assert_eq!(vc.curve_points.len(), 4);
    }

    #[test]
    fn dangling_reference_and_bad_points_are_errors() {
        assert!(engine_config_from_xml(&["<volumes><volume stream=\"AUDIO_STREAM_MUSIC\" deviceCategory=\"DEVICE_CATEGORY_SPEAKER\" ref=\"NOPE\"/></volumes>"]).is_err());
        assert!(engine_config_from_xml(&["<volumes><volume stream=\"AUDIO_STREAM_MUSIC\" deviceCategory=\"DEVICE_CATEGORY_SPEAKER\"><point>abc</point></volume></volumes>"]).is_err());
        assert!(engine_config_from_xml(&["<volumes"]).is_err());
        // unknown streams and categories are skipped like the reference does for what it cannot map
        let c = engine_config_from_xml(&["<volumes><volume stream=\"AUDIO_STREAM_NOPE\" deviceCategory=\"DEVICE_CATEGORY_SPEAKER\"><point>0,0</point></volume></volumes>"]).unwrap();
        assert!(c.volume_groups.is_empty());
    }

    #[test]
    fn load_from_a_dir_falls_back_to_the_built_in_tables() {
        let d = std::env::temp_dir().join(format!("rbaudio-engine-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(load_engine_config(&d), default_engine_config());
        std::fs::write(d.join("audio_policy_volumes.xml"), "<volumes><volume stream=\"AUDIO_STREAM_MUSIC\" deviceCategory=\"DEVICE_CATEGORY_SPEAKER\"><point>0,-100</point><point>100,0</point></volume></volumes>").unwrap();
        std::fs::write(d.join("default_volume_tables.xml"), "<volumes/>").unwrap();
        let c = load_engine_config(&d);
        assert_eq!(c.volume_groups.len(), 1);
        assert_eq!(c.volume_groups[0].volume_curves[0].curve_points.len(), 2);
        std::fs::write(d.join("audio_policy_volumes.xml"), "garbage").unwrap();
        assert_eq!(load_engine_config(&d), default_engine_config());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn surround_defaults() {
        let s = default_surround_sound_config();
        assert_eq!(s.format_families.len(), 11);
        assert_eq!(s.format_families[9].primary_format.encoding, "audio/mp4a.40.02");
        assert_eq!(s.format_families[9].sub_formats.len(), 4);
        assert_eq!(s.format_families[0].primary_format.type_, audio_format_type::NON_PCM);
    }
}
