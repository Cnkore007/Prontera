//! Pure Boss show-effect resolution: server-started ground warnings and ringed waves.
//!
//! Upstream `BossSkillSets.Warnings.cs`. The client show timeline and
//! `Lua_Config_EffectData` are exported data; no protocol or world state lives here.

use serde_json::Value;

use crate::{int, number, numbers, GameData};

/// One show-driven Boss displacement. Positive `distance` is knockback metres;
/// negative distance is the pull's stopping distance in front of the boss.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossDisplacement {
    pub kind: BossDisplacementKind,
    pub effect: i32,
    pub ms: i32,
    pub distance: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BossDisplacementKind {
    Charge,
    Push,
}

/// Resolves the show's lowest-id movement effect into a boss charge or a
/// player knockback/pull, matching upstream `Charge`/`Push`.
pub fn displacement(row: &Value, data: &GameData) -> Option<BossDisplacement> {
    let show = int(row, "_iScriptShow");
    let (effect, ms, curve) = (show * 100..show * 100 + 100).find_map(|id| {
        let point = data
            .table("skills/Lua_Config_EffectData")
            .get(&id.to_string())?
            .get("m_kPoint")?;
        (point.get("m_bMovement").and_then(Value::as_bool) == Some(true)).then(|| {
            (
                id,
                point.get("m_iMovementTime").and_then(number).unwrap_or(0.0) as i32,
                point
                    .get("m_kMoveCurveName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        })
    })?;
    let name = row
        .get("_iName")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_i64)
        .map(|id| data.text(id))
        .unwrap_or("");
    let description = row
        .get("_iDescription")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
        .and_then(Value::as_i64)
        .map(|id| data.text(id))
        .unwrap_or("");
    let text = format!("{name} {description}").to_ascii_lowercase();
    let pull = curve.contains('勾')
        || curve.contains('吸')
        || curve.contains('拉')
        || text.contains("pull");
    let knock = curve.contains("击退")
        || curve.contains("震退")
        || text.contains("knock")
        || text.contains("repel");
    let kind = if pull || knock {
        BossDisplacementKind::Push
    } else {
        BossDisplacementKind::Charge
    };
    Some(BossDisplacement {
        kind,
        effect: effect as i32,
        ms: if ms > 0 { ms } else { 300 },
        distance: if kind == BossDisplacementKind::Push {
            if pull {
                -1.0
            } else {
                3.0
            }
        } else {
            0.0
        },
    })
}

/// One server-started `WarningRange` effect, relative to the cast start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossSkillWarning {
    pub effect: i32,
    pub start_ms: i64,
    pub yaw_deg: f32,
}

/// One wave's inner/outer radii in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossHitRing {
    pub inner: f32,
    pub outer: f32,
}

/// The server-side geometry and countdown of one `WarningRange` effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BossSkillWarningShape {
    pub duration_ms: u64,
    pub radius: f32,
    pub inner: f32,
    pub outer: f32,
    pub length: f32,
    pub width: f32,
}

/// Reads one `Lua_Config_EffectData.m_kPoint.m_kWarningRange` row.
pub fn warning_shape(data: &GameData, effect: i64) -> Option<BossSkillWarningShape> {
    let warning = data
        .table("skills/Lua_Config_EffectData")
        .get(&effect.to_string())?
        .get("m_kPoint")?
        .get("m_kWarningRange")?;
    let field = |name| warning.get(name).and_then(number).unwrap_or(0.0).max(0.0);
    Some(BossSkillWarningShape {
        duration_ms: (field("m_fDuration") * 1_000.0).round() as u64,
        radius: field("m_fRadius") as f32,
        inner: field("m_fInnerRadius") as f32,
        outer: field("m_fOuterRadius") as f32,
        length: field("m_fLength") as f32,
        width: field("m_fWidth") as f32,
    })
}

/// Maps a show point in seconds onto the chant/action timeline in milliseconds.
pub fn impact_offset_ms(show: &Value, point: f64, chant_ms: i64, action_ms: i64) -> i64 {
    let times = show
        .get("m_kState")
        .map(|state| numbers(state, "Time"))
        .unwrap_or_default();
    let (chant, end) = if times.len() >= 3 {
        (times[1], times[2])
    } else {
        (0.0, 1.0)
    };
    let ms = if point < chant && chant > 0.0 {
        point / chant * chant_ms as f64
    } else {
        chant_ms as f64
            + ((point - chant) / (end - chant).max(0.001)).clamp(0.0, 1.0) * action_ms as f64
    };
    ms.round_ties_even().max(0.0) as i64
}

/// The show's distinct attack points on the cast timeline, capped like upstream.
pub fn hit_points_ms(
    row: &Value,
    data: &GameData,
    chant_ms: i64,
    action_ms: i64,
    max_hits: usize,
) -> Vec<i64> {
    let fallback = (chant_ms + action_ms * 7 / 10).max(0);
    let Some(show) = data.skill_template(int(row, "_iScriptShow")) else {
        return vec![fallback];
    };
    let mut points = numbers(show, "m_kAtkPoints")
        .into_iter()
        .filter(|point| *point >= 0.0)
        .collect::<Vec<_>>();
    points.sort_by(f64::total_cmp);
    points.dedup();
    if points.is_empty() || (action_ms >= 1_000 && points.iter().all(|point| *point < 0.05)) {
        return vec![fallback];
    }
    let mut hits = Vec::new();
    for point in points {
        let ms = impact_offset_ms(show, point, chant_ms, action_ms);
        if hits.last() != Some(&ms) {
            hits.push(ms);
            if hits.len() >= max_hits.max(1) {
                break;
            }
        }
    }
    hits
}

/// Resolves the warnings the server must start because the show does not play them.
pub fn ground_warnings(
    row: &Value,
    data: &GameData,
    chant_ms: i64,
    action_ms: i64,
    hits: &[i64],
) -> Vec<BossSkillWarning> {
    let Some(hit) = hits.first().copied() else {
        return Vec::new();
    };
    let Some(show) = data.skill_template(int(row, "_iScriptShow")) else {
        return Vec::new();
    };
    let timeline = show_timeline(show);
    if timeline
        .iter()
        .any(|(effect, _)| effect_warning(data, *effect).is_some())
    {
        return Vec::new();
    }
    let listed = timeline
        .iter()
        .map(|(effect, _)| *effect)
        .collect::<std::collections::HashSet<_>>();
    let show_id = int(row, "_iScriptShow");
    let warnings = (0..100)
        .filter_map(|offset| {
            let id = show_id * 100 + offset;
            if listed.contains(&id) {
                return None;
            }
            let warning = effect_warning(data, id)?;
            Some((id, warning.duration_ms))
        })
        .collect::<Vec<_>>();
    if warnings.is_empty() {
        return Vec::new();
    }
    let eruptions = eruptions(data, &timeline);
    if eruptions.len() < warnings.len() || eruptions.len() < 2 {
        return warnings
            .into_iter()
            .map(|(effect, duration)| BossSkillWarning {
                effect: effect as i32,
                start_ms: (hit - duration).max(0),
                yaw_deg: 0.0,
            })
            .collect();
    }
    eruptions
        .into_iter()
        .enumerate()
        .map(|(index, (seconds, yaw))| {
            let (effect, duration) = warnings[index % warnings.len()];
            let end = impact_offset_ms(show, seconds, chant_ms, action_ms);
            BossSkillWarning {
                effect: effect as i32,
                start_ms: (end - duration).max(0),
                yaw_deg: yaw,
            }
        })
        .collect()
}

/// Resolves one ring per wave when every hit has exactly one matching caster-anchored warning.
pub fn hit_rings(
    row: &Value,
    data: &GameData,
    chant_ms: i64,
    action_ms: i64,
    hits: &[i64],
) -> Vec<BossHitRing> {
    if hits.len() < 2 {
        return Vec::new();
    }
    let Some(show) = data.skill_template(int(row, "_iScriptShow")) else {
        return Vec::new();
    };
    let rings = show_timeline(show)
        .into_iter()
        .filter_map(|(effect, seconds)| {
            let warning = effect_warning(data, effect)?;
            if warning.target != 0 || warning.has_offset || !matches!(warning.shape, 1 | 5) {
                return None;
            }
            let end = impact_offset_ms(
                show,
                seconds + warning.duration_seconds,
                chant_ms,
                action_ms,
            );
            let (inner, outer) = if warning.shape == 1 {
                (0.0, warning.radius)
            } else {
                (warning.inner, warning.outer)
            };
            Some((end, BossHitRing { inner, outer }))
        })
        .collect::<Vec<_>>();
    if rings.len() != hits.len() {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(hits.len());
    for hit in hits {
        let mut matching = rings.iter().filter(|(end, _)| (*end - *hit).abs() <= 250);
        let Some((_, ring)) = matching.next() else {
            return Vec::new();
        };
        if matching.next().is_some() || result.contains(ring) {
            return Vec::new();
        }
        result.push(*ring);
    }
    result
}

#[derive(Debug, Clone, Copy)]
struct EffectWarning {
    duration_seconds: f64,
    duration_ms: i64,
    shape: i64,
    target: i64,
    has_offset: bool,
    radius: f32,
    inner: f32,
    outer: f32,
}

fn effect_warning(data: &GameData, effect: i64) -> Option<EffectWarning> {
    let row = data
        .table("skills/Lua_Config_EffectData")
        .get(&effect.to_string())?;
    let warning = row.get("m_kPoint")?.get("m_kWarningRange")?;
    let duration_seconds = warning.get("m_fDuration").and_then(number).unwrap_or(0.0);
    let shape = int(warning, "m_eShapeType");
    Some(EffectWarning {
        duration_seconds,
        duration_ms: (duration_seconds * 1000.0) as i64,
        shape,
        target: int(warning, "m_eTargetType"),
        has_offset: warning.get("m_kOffset").is_some(),
        radius: warning.get("m_fRadius").and_then(number).unwrap_or(0.0) as f32,
        inner: warning
            .get("m_fInnerRadius")
            .and_then(number)
            .unwrap_or(0.0) as f32,
        outer: warning
            .get("m_fOuterRadius")
            .and_then(number)
            .unwrap_or(0.0) as f32,
    })
}

fn show_timeline(show: &Value) -> Vec<(i64, f64)> {
    let Some(shows) = first_array(show, "m_kShows") else {
        return Vec::new();
    };
    let Some(points) = first_array(show, "m_kPoints") else {
        return Vec::new();
    };
    shows
        .iter()
        .zip(points)
        .filter_map(|(entry, point)| {
            let effect = entry.as_array()?.first()?.as_f64()? as i64;
            Some((effect, number(point)?))
        })
        .collect()
}

fn first_array<'a>(row: &'a Value, field: &str) -> Option<&'a Vec<Value>> {
    row.get(field)?
        .as_object()?
        .values()
        .find_map(Value::as_array)
}

fn eruptions(data: &GameData, timeline: &[(i64, f64)]) -> Vec<(f64, f32)> {
    let placed = timeline
        .iter()
        .filter_map(|(effect, seconds)| {
            let row = data
                .table("skills/Lua_Config_EffectData")
                .get(&effect.to_string())?;
            let gfx = row
                .get("m_kPoint")?
                .get("m_kGfxList")?
                .as_array()?
                .first()?;
            let name = gfx.get("m_kGfxName")?.as_str()?;
            if is_wind_up(name) {
                return None;
            }
            let yaw = gfx
                .get("m_kBindRotate")
                .and_then(Value::as_array)
                .and_then(|rotate| rotate.get(1))
                .and_then(number)
                .unwrap_or(0.0) as f32;
            Some((*seconds, name.to_string(), yaw))
        })
        .collect::<Vec<_>>();
    let mut groups = std::collections::BTreeMap::<String, Vec<(f64, f32)>>::new();
    for (seconds, name, yaw) in placed {
        groups.entry(name).or_default().push((seconds, yaw));
    }
    groups
        .into_values()
        .filter(|group| {
            let mut yaws = group.iter().map(|(_, yaw)| *yaw).collect::<Vec<_>>();
            yaws.sort_by(f32::total_cmp);
            yaws.dedup();
            yaws.len() >= 2
        })
        .max_by(|left, right| {
            left.iter()
                .map(|(seconds, _)| *seconds)
                .fold(0.0_f64, f64::max)
                .total_cmp(
                    &right
                        .iter()
                        .map(|(seconds, _)| *seconds)
                        .fold(0.0_f64, f64::max),
                )
        })
        .unwrap_or_default()
}

fn is_wind_up(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("_shifa") || name.contains("_start") || name.contains("warning")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn load(skill: Value, show: Value, effects: Value) -> (GameData, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "ro3-boss-effects-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::fs::write(
            root.join("config/SkillConfig.json"),
            serde_json::to_vec(&json!({"100": skill})).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("skills/skill_100.json"),
            serde_json::to_vec(&json!({"100": show})).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("skills/Lua_Config_EffectData.json"),
            serde_json::to_vec(&effects).unwrap(),
        )
        .unwrap();
        (GameData::load(&root), root)
    }

    fn row() -> Value {
        json!({"_iID":100,"_iScriptShow":100})
    }

    #[test]
    fn movement_effects_classify_charge_knockback_and_pull() {
        for (curve, time, kind, ms, distance) in [
            ("charge", 450, BossDisplacementKind::Charge, 450, 0.0),
            ("击退", 0, BossDisplacementKind::Push, 300, 3.0),
            ("勾", 700, BossDisplacementKind::Push, 700, -1.0),
        ] {
            let effects = json!({
                "10000":{"m_kPoint":{"m_bMovement":true,"m_iMovementTime":time,"m_kMoveCurveName":curve}},
                "10001":{"m_kPoint":{"m_bMovement":true,"m_iMovementTime":9,"m_kMoveCurveName":"击退"}}
            });
            let (data, root) = load(row(), json!({}), effects);
            assert_eq!(
                displacement(&row(), &data),
                Some(BossDisplacement {
                    kind,
                    effect: 10000,
                    ms,
                    distance
                })
            );
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn hit_points_use_the_show_timeline_and_fallback() {
        let show = json!({
            "m_kAtkPoints":[0.5,2.0,4.0,2.0],
            "m_kState":{"Time":[0.0,1.0,5.0]}
        });
        let (data, root) = load(row(), show.clone(), json!({}));
        assert_eq!(
            hit_points_ms(&row(), &data, 400, 800, 6),
            vec![200, 600, 1000]
        );
        assert_eq!(hit_points_ms(&row(), &data, 400, 800, 2), vec![200, 600]);
        let zero = json!({"m_kAtkPoints":[0.0,0.0],"m_kState":{"Time":[0.0,1.0,5.0]}});
        let (data, root2) = load(row(), zero, json!({}));
        assert_eq!(hit_points_ms(&row(), &data, 400, 2_000, 6), vec![1_800]);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(root2);
    }

    #[test]
    fn turning_eruptions_reuse_unshown_warnings_in_id_order() {
        let show = json!({
            "m_kState":{"Time":[0.0,0.0,5.0]},
            "m_kShows":{"1000000":[[10000,1],[10001,1],[10002,1],[10003,1],[10004,1],[10005,1]]},
            "m_kPoints":{"1000000":[1.0,2.0,3.0,4.0,5.0,6.0]}
        });
        let mut effects = serde_json::Map::new();
        for (id, yaw) in [
            (10000, 0.0),
            (10001, 120.0),
            (10002, 240.0),
            (10003, 60.0),
            (10004, 180.0),
            (10005, 300.0),
        ] {
            effects.insert(
                id.to_string(),
                json!({"m_kPoint":{"m_kGfxList":[{"m_kGfxName":"eruption","m_kBindRotate":[0.0,yaw,0.0]}]}}),
            );
        }
        for id in [10006, 10007, 10008, 10017] {
            effects.insert(
                id.to_string(),
                json!({"m_kPoint":{"m_kWarningRange":{"m_fDuration":1.0}}}),
            );
        }
        let (data, root) = load(row(), show, Value::Object(effects));
        let warnings = ground_warnings(
            &row(),
            &data,
            0,
            5_000,
            &[1_000, 2_000, 3_000, 4_000, 5_000, 6_000],
        );
        assert_eq!(
            warnings
                .iter()
                .map(|warning| warning.effect)
                .collect::<Vec<_>>(),
            vec![10006, 10007, 10008, 10017, 10006, 10007]
        );
        assert_eq!(
            warnings
                .iter()
                .map(|warning| warning.yaw_deg)
                .collect::<Vec<_>>(),
            vec![0.0, 120.0, 240.0, 60.0, 180.0, 300.0]
        );
        assert_eq!(
            warnings
                .iter()
                .map(|warning| warning.start_ms)
                .collect::<Vec<_>>(),
            vec![0, 1_000, 2_000, 3_000, 4_000, 4_000]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ringed_waves_resolve_one_distinct_ring_per_hit() {
        let show = json!({
            "m_kState":{"Time":[0.0,0.0,5.0]},
            "m_kShows":{"1000000":[[10000,1],[10001,1],[10002,1]]},
            "m_kPoints":{"1000000":[0.5,1.5,2.5]}
        });
        let mut effects = serde_json::Map::new();
        for (id, shape, radius, inner, outer) in [
            (10000, 1, 8.0, 0.0, 0.0),
            (10001, 5, 0.0, 8.0, 16.0),
            (10002, 5, 0.0, 16.0, 24.0),
        ] {
            effects.insert(
                id.to_string(),
                json!({"m_kPoint":{"m_kWarningRange":{
                    "m_fDuration":1.0,"m_eShapeType":shape,"m_eTargetType":0,
                    "m_fRadius":radius,"m_fInnerRadius":inner,"m_fOuterRadius":outer
                }}}),
            );
        }
        let (data, root) = load(row(), show, Value::Object(effects));
        let rings = hit_rings(&row(), &data, 0, 5_000, &[1_500, 2_500, 3_500]);
        assert_eq!(
            rings,
            vec![
                BossHitRing {
                    inner: 0.0,
                    outer: 8.0
                },
                BossHitRing {
                    inner: 8.0,
                    outer: 16.0
                },
                BossHitRing {
                    inner: 16.0,
                    outer: 24.0
                },
            ]
        );
        assert!(hit_rings(&row(), &data, 0, 5_000, &[1_500, 1_600, 3_500]).is_empty());
        assert!(ground_warnings(&row(), &data, 0, 5_000, &[1_500, 2_500, 3_500]).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
