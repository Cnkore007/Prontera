//! Data-driven scripted dungeon steps backed by the upstream reconstruction.
//!
//! The first slice supports point/region/plot/message triggers, fights, story
//! starts, post-step teleports and holds. Actor specs are parsed and validated
//! by the helpers below (upstream `NPCConfig._iNPCType` 1/2 only, stable
//! `(npc, point)` ids, buff sets and scene-actor UID namespace). The runtime
//! helpers in this module build actor snapshots, drive AOI enter/leave, apply
//! actor buff add/remove updates and dispose of retired-UID 32700 interactions.
//! `lib.rs` owns one [`SceneActors`] per scripted instance and calls those
//! helpers from step start, AOI sync, interaction and cleanup paths. Slide and
//! shuffle specs have pure models plus an external-state, two-phase runtime:
//! [`MechanicsRuntime`] plans and preflights whole batches before committing, and
//! [`ScriptedMechanicsWorld`] dispatches their effects through `LoopState`.
//! [`parse_scene`] accepts the evidenced delayed-clear policy, interaction
//! completions, non-empty ignore lists and shell-game reactions. The reaction
//! helpers map a validated ring interaction through its one action-210 message
//! to the post-swap Bell slot; ambiguous message/ring mappings fail closed.
//! `lib.rs` still owns the final step/tick and 32700 wiring for those helpers.
//! Companion actors are validated and run by `scripted_companions`; they are
//! kept separate from ordinary scene actors and monster waves. Seek is driven
//! by a generation-tagged, single-callback runtime on the world tick; its
//! points complete only the winning lookup.

use std::collections::{HashMap, HashSet};

use ro3_data::{GameData, MapPoint, WorldNpc, WorldNpcKind};
use ro3_proto::romsg::{
    custom_param, entity_base, AoIBuffInfo, AoIProperty, AoIViewChangeData, AoiAttrChange,
    BuffInfo, BuffRemoveNotify, BuffUpdateNotify, CustomData, CustomDataChange, CustomParam,
    EntityBase, EntityState, MovementChangeNtf, MovementInfo, MovementTransitionType, MovementType,
    MovementWalk, MsgSource, NpcInteractionReq, NpcInteractionRsp, SystemBoardCastMsgNtf,
    UseInSkillInfo, Vec3,
};
use serde_json::Value;

use crate::aoi;
use crate::{msg_id, LoopState};

/// Upstream `ScriptedDungeonService.SceneActorUidBase`: scene actors use their
/// own UID namespace below 2^53 so a 32700 on them never reaches world NPCs.
pub const SCENE_ACTOR_UID_BASE: u64 = 1 << 47;
pub const SCENE_ACTOR_UID_LIMIT: u64 = SCENE_ACTOR_UID_BASE << 1;
/// `LC_DunGeon_VarDefine` PGuideWayList: scene-editor routes the client draws.
pub const GUIDE_WAY_VAR: i32 = 10021;

pub fn is_scene_actor_uid(uid: u64) -> bool {
    (SCENE_ACTOR_UID_BASE..SCENE_ACTOR_UID_LIMIT).contains(&uid)
}

/// The `NPCConfig._iNPCType` values used by scripted scene actors: 1 is a
/// monster unit, 2 an NPC, 4 a trigger, and 10 a bullet/prop unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    Monster,
    Npc,
    Trigger,
    Prop,
}

impl ActorKind {
    pub fn from_npc_type(npc_type: i64) -> Option<Self> {
        match npc_type {
            1 => Some(Self::Monster),
            2 => Some(Self::Npc),
            4 => Some(Self::Trigger),
            10 => Some(Self::Prop),
            _ => None,
        }
    }

    /// Entity type the client receives (`UT_Monster` 1, `UT_Npc` 2, trigger 4, bullet 10).
    pub fn entity_type(self) -> i32 {
        match self {
            Self::Monster => 1,
            Self::Npc => 2,
            Self::Trigger => 4,
            Self::Prop => 10,
        }
    }
}

/// A scene actor's identity while a step is shown: upstream matches shown
/// actors to the next step by `NpcId && Point`, so the pair is the stable id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActorId {
    pub npc: i32,
    pub point: i64,
}

/// A scene actor spec (`actors[]`): NPCConfig id at a scene-editor point with
/// optional buff (BuffConfig) ids and an inferred placement offset.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneActor {
    pub npc: i32,
    pub point: i64,
    pub buffs: Vec<i32>,
    pub offset: [f32; 2],
    pub companion: bool,
}

impl SceneActor {
    pub fn id(&self) -> ActorId {
        ActorId {
            npc: self.npc,
            point: self.point,
        }
    }
}

/// A step's steerable slide (`slide`, upstream `ReconstructedDungeons.Slide`).
/// `side_cm`/`down_cm` are the client's `Player_SlideSpeed` pair (cm/s);
/// `end_skill` is the SkillConfig animation played when the step completes
/// (0: none); `camera` is the `Player_SlideCameraId` (0: client's own) and
/// `buff` the BuffConfig row carried from the slide's start (0: none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slide {
    pub side_cm: i32,
    pub down_cm: i32,
    pub end_skill: i32,
    pub camera: i32,
    pub buff: i32,
}

/// A shell game's shuffle (`shuffle`, upstream `ReconstructedDungeons.Shuffle`).
/// Katie's Bell starts at `hidden` and each `(from, to)` swap trades the Bells
/// at those points; `lanes` maps each Bell point to the mark in front of it and
/// `after` are the ring NPCs held back until the swaps finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shuffle {
    pub bell: i32,
    pub hidden: i64,
    pub swaps: Vec<(i64, i64)>,
    pub lanes: HashMap<i64, i64>,
    pub speed_cm: i32,
    pub after: Vec<i32>,
    pub say: i32,
    pub ring: i32,
    pub cat_npc: i32,
    pub cat_from: i64,
}

impl Shuffle {
    /// Where Katie's Bell stands once the swaps are done (upstream `Ends`).
    pub fn ends(&self) -> i64 {
        self.swaps.iter().fold(self.hidden, |at, &(from, to)| {
            if at == from {
                to
            } else if at == to {
                from
            } else {
                at
            }
        })
    }
}

/// A reaction line and its actor-buff effect. `on` is an NPCConfig id, not a
/// scene point: the shell game has several Bells, so runtime callers must also
/// supply the selected live actor UID when planning the effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionEffect {
    pub say: i32,
    pub buff: i32,
    pub on: i32,
}

/// One step's reaction block. The reconstructed shell game is the only evidence
/// for this shape, so validation deliberately requires a shuffle and keeps the
/// speaker and effect target explicit instead of guessing among duplicate NPCs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepReaction {
    pub speaker: i32,
    pub start: Vec<i32>,
    pub ignored: ReactionEffect,
    pub complete: ReactionEffect,
}

/// Scene-level clear policy, carried on the terminal step's [`StepMechanics`].
/// This preserves the public shapes of [`ScriptedScene`] and [`ScriptedStep`]
/// while making the policy travel with a cloned scene into `LoopState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SceneClearPolicy {
    pub continue_after_ms: u64,
    pub leaves_after_clear: bool,
}

/// A boss sweep with cover in front of it (upstream
/// `ReconstructedDungeons.Shelter`). Width and depth are metres; width is the
/// full shadow width, not its half-width. The first warning is half a cycle
/// after the step starts, then the strike follows `warn_ms` later.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shelter {
    pub boss: i32,
    pub cover: i32,
    pub tip: i32,
    pub skill: i64,
    pub every_ms: u64,
    pub warn_ms: u64,
    pub width: f32,
    pub depth: f32,
}

impl Shelter {
    /// Upstream `RaidTrialGeometry.Sheltered`: behind the cover as seen from
    /// the boss, past it along that line, within the shadow's full width and
    /// depth. Degenerate/non-finite geometry fails closed.
    pub fn sheltered(
        &self,
        boss_x: f32,
        boss_z: f32,
        cover_x: f32,
        cover_z: f32,
        x: f32,
        z: f32,
    ) -> bool {
        if ![
            boss_x, boss_z, cover_x, cover_z, x, z, self.width, self.depth,
        ]
        .iter()
        .all(|value| value.is_finite())
            || self.width <= 0.0
            || self.depth <= 0.0
        {
            return false;
        }
        let vx = cover_x - boss_x;
        let vz = cover_z - boss_z;
        let distance = (vx * vx + vz * vz).sqrt();
        if distance < 0.5 {
            return false;
        }
        let ux = vx / distance;
        let uz = vz / distance;
        let wx = x - boss_x;
        let wz = z - boss_z;
        let along = wx * ux + wz * uz;
        let across = (wx * uz - wz * ux).abs();
        along >= distance && along <= distance + self.depth && across <= self.width
    }
}

/// Moonlight Flower's hide-and-seek game (upstream `ReconstructedDungeons.Seek`).
/// The step's Point triggers are hiding places, not immediate completions.
#[derive(Debug, Clone, PartialEq)]
pub struct Seek {
    pub rounds: i32,
    pub searched_radius: f32,
    pub opening: Vec<i32>,
    pub round: i32,
    pub countdown: i32,
    pub longer: i32,
    pub won: i32,
    pub found: i32,
}

/// The ride/slide/shuffle/reaction/shelter/seek blocks of one scripted step, parsed
/// independently of [`ScriptedStep`]. Scene-level clear fields are attached to
/// the terminal step by [`parse_scene`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepMechanics {
    /// `None`: the scene does not author per-step routes; `Some([])`: hide all.
    pub guides: Option<Vec<i64>>,
    pub cannon: Option<Cannon>,
    pub ride: Option<Ride>,
    pub slide: Option<Slide>,
    pub shuffle: Option<Shuffle>,
    pub reaction: Option<StepReaction>,
    pub shelter: Option<Shelter>,
    pub seek: Option<Seek>,
    pub clear_policy: SceneClearPolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cannon {
    pub interaction: i64,
    pub fire: i32,
}

/// Upstream `ReconstructedDungeons.ScriptedStep` ride fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ride {
    pub route: i64,
    pub drive_to: i64,
    pub alone: bool,
    pub speed_percent: i32,
}

/// A scene-editor point plus the actor's authored placement offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActorPlacement {
    pub pos: [f32; 3],
    pub face: f32,
}

/// Applies an actor `[x, z]` offset to a scene point. Non-finite coordinates fail
/// closed instead of turning into an unplaceable entity.
pub fn actor_placement(point: MapPoint, offset: [f32; 2]) -> Option<ActorPlacement> {
    if ![point.x, point.y, point.z, point.face, offset[0], offset[1]]
        .iter()
        .all(|value| value.is_finite())
    {
        return None;
    }
    let x = point.x + offset[0];
    let z = point.z + offset[1];
    if !x.is_finite() || !z.is_finite() {
        return None;
    }
    Some(ActorPlacement {
        pos: [x, point.y, z],
        face: point.face,
    })
}

/// Client-data lookups needed to validate an actor spec. Implemented by the
/// world adapter once `lib.rs` wires actors in.
pub trait ActorResolver {
    /// `NPCConfig._iNPCType` for an NPCConfig id; `None` when the row is absent.
    fn npc_type(&self, npc: i32) -> Option<i64>;
    fn has_point(&self, point: i64) -> bool;
    fn has_buff(&self, buff: i32) -> bool;
    fn has_guide_route(&self, _route: i64) -> bool {
        false
    }

    /// Scene-editor point placement for runtime sync. Resolvers that only model
    /// validation can leave this as `None`; runtime sync then fails closed.
    fn placement(&self, _point: i64, _offset: [f32; 2]) -> Option<ActorPlacement> {
        None
    }

    /// `BuffConfig._iTime` for a buff config id; non-positive/absent uses 60 s.
    fn buff_duration_ms(&self, _buff: i32) -> Option<i64> {
        None
    }

    /// `BuffConfig._iBuffID` grouping used when an added buff replaces a row.
    fn buff_group(&self, _buff: i32) -> Option<i64> {
        None
    }

    /// `ChatConfig` row presence used by shuffle announcement lines.
    fn has_chat(&self, _chat: i32) -> bool {
        false
    }

    /// `ChatConfig._iTime` in milliseconds. `None` means a missing row or a
    /// malformed duration; callers must distinguish these before using seek's
    /// absent-row-only 5000 ms fallback.
    fn chat_time_ms(&self, _chat: i32) -> Option<u64> {
        None
    }

    /// `SkillConfig` row presence used by a slide's end animation.
    fn has_skill(&self, _skill: i32) -> bool {
        false
    }

    /// Scene-editor point for walk paths and shuffle timing. Validation-only
    /// resolvers that only implement [`ActorResolver::has_point`] leave this as
    /// `None`; schedule helpers then fail closed.
    fn scene_point(&self, _point: i64) -> Option<MapPoint> {
        None
    }

    /// `MonsterTemplate.speed_cm` for the shuffle cat. Non-monster NPCs and
    /// missing rows leave this `None`; the shuffle falls back to 300 cm/s.
    fn npc_speed_cm(&self, _npc: i32) -> Option<i32> {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedActor {
    pub id: ActorId,
    pub kind: ActorKind,
    pub buffs: Vec<i32>,
    pub offset: [f32; 2],
}

/// Validates one ordinary actor against client data: known NPCConfig type 1/2/4/10,
/// point and buffs. Companion actors use `scripted_companions` validation.
pub fn validate_actor(actor: &SceneActor, resolver: &impl ActorResolver) -> Option<ResolvedActor> {
    if actor.npc <= 0 || actor.point <= 0 || actor.companion {
        return None;
    }
    if !actor.offset.iter().all(|value| value.is_finite()) {
        return None;
    }
    let mut seen_buffs = HashSet::new();
    for buff in &actor.buffs {
        if *buff <= 0 || !seen_buffs.insert(*buff) || !resolver.has_buff(*buff) {
            return None;
        }
    }
    let kind = ActorKind::from_npc_type(resolver.npc_type(actor.npc)?)?;
    if !resolver.has_point(actor.point) {
        return None;
    }
    Some(ResolvedActor {
        id: actor.id(),
        kind,
        buffs: actor.buffs.clone(),
        offset: actor.offset,
    })
}

/// Validates a step's actor list, rejecting duplicate actor ids atomically.
pub fn validate_actors(
    actors: &[SceneActor],
    resolver: &impl ActorResolver,
) -> Option<Vec<ResolvedActor>> {
    let mut seen = HashSet::new();
    let mut resolved = Vec::with_capacity(actors.len());
    for actor in actors {
        if !seen.insert(actor.id()) {
            return None;
        }
        resolved.push(validate_actor(actor, resolver)?);
    }
    Some(resolved)
}

/// Validates a slide's client-data references. Upstream imposes no numeric
/// range on the two speeds; optional non-zero `endSkill` and `buff` rows must
/// resolve. `camera` is a client Camera row with no server export, so it is
/// carried through as authored.
pub fn validate_slide(slide: &Slide, resolver: &impl ActorResolver) -> bool {
    (slide.end_skill == 0 || (slide.end_skill > 0 && resolver.has_skill(slide.end_skill)))
        && (slide.buff == 0 || (slide.buff > 0 && resolver.has_buff(slide.buff)))
}

/// Validates a shuffle exactly like upstream `DungeonCatalog.ShuffleResolves`:
/// the Bells stand at every swap endpoint and have a lane mark, Katie and her
/// place exist (when `cat_npc != 0`), the line is a ChatConfig row, held-back
/// rings are the step's actors and Katie's Bell ends where the winning ring
/// stands.
pub fn validate_shuffle(
    actors: &[SceneActor],
    shuffle: &Shuffle,
    resolver: &impl ActorResolver,
) -> bool {
    let bells: HashSet<i64> = actors
        .iter()
        .filter(|actor| actor.npc == shuffle.bell)
        .map(|actor| actor.point)
        .collect();
    let ring = actors.iter().find(|actor| actor.npc == shuffle.ring);
    bells.contains(&shuffle.hidden)
        && shuffle.speed_cm > 0
        && !shuffle.swaps.is_empty()
        && shuffle
            .swaps
            .iter()
            .all(|&(from, to)| from != to && bells.contains(&from) && bells.contains(&to))
        && bells.iter().all(|bell| {
            shuffle
                .lanes
                .get(bell)
                .is_some_and(|lane| resolver.has_point(*lane))
        })
        && (shuffle.cat_npc == 0
            || (resolver.has_point(shuffle.cat_from)
                && matches!(resolver.npc_type(shuffle.cat_npc), Some(1 | 2))))
        && resolver.has_chat(shuffle.say)
        && shuffle
            .after
            .iter()
            .all(|npc| actors.iter().any(|actor| actor.npc == *npc))
        && ring.is_some_and(|ring| {
            shuffle.after.contains(&shuffle.ring) && ring.point == shuffle.ends()
        })
}

/// Validates the only upstream-evidenced reaction shape: a shuffle speaker that
/// is one of the step's actors, known opening lines, and known say/buff rows for
/// both outcomes. Buff effects target the shuffle's Bell NPC; the exact Bell is
/// intentionally resolved later from the chosen ring's point.
pub fn validate_reaction(
    actors: &[SceneActor],
    mechanics: &StepMechanics,
    resolver: &impl ActorResolver,
) -> bool {
    let Some(reaction) = &mechanics.reaction else {
        return true;
    };
    let Some(shuffle) = &mechanics.shuffle else {
        return false;
    };
    let effect_valid = |effect: &ReactionEffect| {
        effect.say > 0
            && effect.buff > 0
            && effect.on > 0
            && effect.on == shuffle.bell
            && resolver.has_chat(effect.say)
            && resolver.has_buff(effect.buff)
    };
    reaction.speaker > 0
        && actors.iter().any(|actor| actor.npc == reaction.speaker)
        && reaction
            .start
            .iter()
            .all(|chat| *chat > 0 && resolver.has_chat(*chat))
        && effect_valid(&reaction.ignored)
        && effect_valid(&reaction.complete)
}

/// Validates seek against the same references as upstream's catalog. The point
/// triggers are exclusively hiding places; mixing in another mechanic would
/// leave competing completion/cleanup paths, so those combinations fail closed.
pub fn validate_seek(
    actors: &[SceneActor],
    complete: &[Trigger],
    seek: &Seek,
    resolver: &impl ActorResolver,
) -> bool {
    validate_seek_shape(actors, seek, resolver)
        && !complete.is_empty()
        && complete.iter().all(|trigger| {
            trigger.kind == TriggerKind::Point
                && trigger.id > 0
                && trigger.radius.is_finite()
                && trigger.radius > 0.0
                && resolver.has_point(trigger.id)
        })
}

fn validate_seek_shape(actors: &[SceneActor], seek: &Seek, resolver: &impl ActorResolver) -> bool {
    !actors.is_empty()
        && seek.rounds > 0
        && seek.searched_radius.is_finite()
        && seek.searched_radius >= 0.0
        && seek
            .opening
            .iter()
            .chain([
                &seek.round,
                &seek.countdown,
                &seek.longer,
                &seek.won,
                &seek.found,
            ])
            .all(|chat| *chat > 0 && resolver.has_chat(*chat))
        && resolver.chat_time_ms(seek.countdown).is_some()
}

/// Validates the slide/shuffle/reaction/shelter/seek blocks parsed for one step
/// atomically, including conflicts with the seek completion protocol.
pub fn validate_step_mechanics(
    actors: &[SceneActor],
    mechanics: &StepMechanics,
    resolver: &impl ActorResolver,
) -> bool {
    let guides_valid = mechanics.guides.as_ref().is_none_or(|routes| {
        routes
            .iter()
            .all(|route| *route > 0 && resolver.has_guide_route(*route))
    });
    let cannon_valid = mechanics.cannon.as_ref().is_none_or(|cannon| {
        cannon.interaction > 0 && cannon.fire > 0 && resolver.has_skill(cannon.fire)
    });
    let ride_valid = mechanics.ride.as_ref().is_none_or(|ride| {
        ride.speed_percent > 0
            && (!ride.alone || ride.route > 0)
            && (ride.route == 0 || resolver.has_guide_route(ride.route))
            && !actors.is_empty()
    });
    let seek_conflict = mechanics.seek.is_some()
        && (mechanics.slide.is_some()
            || mechanics.shuffle.is_some()
            || mechanics.reaction.is_some()
            || mechanics.shelter.is_some()
            || mechanics.ride.is_some());
    guides_valid
        && cannon_valid
        && ride_valid
        && !seek_conflict
        && mechanics
            .slide
            .as_ref()
            .is_none_or(|slide| validate_slide(slide, resolver))
        && mechanics
            .shuffle
            .as_ref()
            .is_none_or(|shuffle| validate_shuffle(actors, shuffle, resolver))
        && validate_reaction(actors, mechanics, resolver)
        && mechanics
            .seek
            .as_ref()
            .is_none_or(|seek| validate_seek_shape(actors, seek, resolver))
}

/// Validates seek's step-specific completion triggers. Kept separate from the
/// actor/mechanics validator because ordinary point validation also applies to
/// steps without seek.
pub fn validate_step_seek_triggers(step: &ScriptedStep, resolver: &impl ActorResolver) -> bool {
    step.mechanics
        .seek
        .as_ref()
        .is_none_or(|seek| validate_seek(&step.actors, &step.complete, seek, resolver) && !step.all)
}

/// Validates a shelter's numeric rules and every upstream catalog reference:
/// its boss is fought by the step, its cover is a shown actor, and the tip and
/// skill rows exist. Actor/point/buff validation remains `validate_actors`' job.
pub fn validate_shelter(
    actors: &[SceneActor],
    fight: &[FightSpawn],
    shelter: &Shelter,
    resolver: &impl ActorResolver,
) -> bool {
    validate_shelter_shape(shelter)
        && fight.iter().any(|spawn| spawn.npc == shelter.boss)
        && actors.iter().any(|actor| actor.npc == shelter.cover)
        && resolver.has_chat(shelter.tip)
        && i32::try_from(shelter.skill).is_ok_and(|skill| resolver.has_skill(skill))
}

/// A live scene actor shown in the current step.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneActorInstance {
    pub uid: u64,
    pub id: ActorId,
    pub kind: ActorKind,
    pub buffs: Vec<i32>,
    pub offset: [f32; 2],
}

impl SceneActorInstance {
    pub fn npc(&self) -> i32 {
        self.id.npc
    }

    pub fn point(&self) -> i64 {
        self.id.point
    }
}

/// One live buff on a scripted scene actor. Scene actors never use player
/// periodic/shield buff semantics, so the runtime only keeps the identity,
/// timeout and wire fields the client needs for the interaction gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorBuff {
    pub guid: i64,
    pub config_id: i32,
    pub expire_ms: u64,
    pub duration_ms: i64,
    pub pile: i32,
    pub source_id: i64,
}

impl ActorBuff {
    /// Actor-bound buffs live with the actor/step; zero expiry means permanent.
    pub fn is_live(&self, now: u64) -> bool {
        self.expire_ms == 0 || self.expire_ms > now
    }

    pub fn wire(&self) -> BuffInfo {
        BuffInfo {
            buff_guid: self.guid,
            config_id: self.config_id,
            expire_time: self.expire_ms as i64,
            duration: self.duration_ms as i32,
            pile_count: self.pile,
            is_total_time: true,
            source_id: self.source_id,
        }
    }
}

/// Buffs placed/replaced and GUIDs removed by one actor buff update.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActorBuffDelta {
    pub added: Vec<ActorBuff>,
    pub removed_guids: Vec<i64>,
}

/// Client-table entity values needed to build a scene-actor entity snapshot.
/// Monster values match [`ro3_data::MonsterTemplate`]; NPC values match the
/// scene NPC entity builder in `lib.rs`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActorEntityProfile {
    pub name: String,
    pub camp: i32,
    pub element_type: i32,
    pub level: i32,
    pub max_hp: i64,
    pub hp: i64,
    pub max_sp: i64,
    pub speed_cm: i32,
}

/// Builds the actor snapshot profile from client data. Missing rows fail closed.
pub fn actor_entity_profile(
    data: &GameData,
    actor: &SceneActorInstance,
) -> Option<ActorEntityProfile> {
    match actor.kind {
        ActorKind::Monster => {
            let template = ro3_data::MonsterTemplate::resolve(data, actor.npc())?;
            Some(ActorEntityProfile {
                name: String::new(),
                camp: template.camp,
                element_type: template.element,
                level: template.level,
                max_hp: template.max_hp,
                hp: template.max_hp,
                max_sp: template.max_sp,
                speed_cm: template.speed_cm,
            })
        }
        ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
            let row = data.row("NPCConfig", i64::from(actor.npc()))?;
            Some(ActorEntityProfile {
                name: data.display_text_of(row, "_kName"),
                camp: ro3_data::int(row, "_iCamp") as i32,
                element_type: 0,
                level: ro3_data::int(row, "_iLevel") as i32,
                max_hp: 0,
                hp: 0,
                max_sp: 0,
                speed_cm: ro3_data::int(row, "_iSpeed") as i32,
            })
        }
    }
}

/// Builds the `EntityBase` snapshot for a shown scene actor. Monster snapshots
/// mirror `lib.rs::monster_entity`; NPC snapshots reuse `lib.rs::npc_entity`
/// and add the actor's live buff gate and placement.
pub fn actor_entity_snapshot(
    actor: &SceneActorInstance,
    placement: ActorPlacement,
    profile: &ActorEntityProfile,
    buffs: &[BuffInfo],
    born_time_ms: u64,
    now: u64,
) -> EntityBase {
    let buff_data = (!buffs.is_empty()).then(|| AoIBuffInfo {
        add_buffs: buffs.to_vec(),
        remove_buffs: Vec::new(),
    });
    match actor.kind {
        ActorKind::Monster => EntityBase {
            uuid: actor.uid,
            entity_template_id: actor.npc() as u64,
            entity_type: 1,
            name: String::new(),
            entity_camp: profile.camp as i64,
            element_type: profile.element_type,
            state: EntityState::Alive as i32,
            born_time_ms: born_time_ms as i64,
            face: placement.face,
            property: vec![
                AoIProperty {
                    idx: 101,
                    data: profile.max_hp,
                    base_data: profile.max_hp,
                },
                AoIProperty {
                    idx: 2000,
                    data: profile.hp,
                    base_data: profile.hp,
                },
                AoIProperty {
                    idx: 2002,
                    data: profile.level as i64,
                    base_data: profile.level as i64,
                },
                AoIProperty {
                    idx: 113,
                    data: profile.speed_cm as i64,
                    base_data: profile.speed_cm as i64,
                },
                AoIProperty {
                    idx: 102,
                    data: profile.max_sp,
                    base_data: profile.max_sp,
                },
                AoIProperty {
                    idx: 2001,
                    data: profile.max_sp,
                    base_data: profile.max_sp,
                },
            ],
            notify_type: entity_base::NotifyType::All as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: placement.pos[0],
                    y: placement.pos[1],
                    z: placement.pos[2],
                }),
                server_time: now as i64,
                face: placement.face,
                ..Default::default()
            }),
            buff_data,
            ..Default::default()
        },
        ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
            let npc = WorldNpc {
                uid: actor.uid as i64,
                scene: 0,
                kind: WorldNpcKind::Npc,
                npc_id: actor.npc(),
                name: profile.name.clone(),
                camp: profile.camp,
                x: placement.pos[0],
                y: placement.pos[1],
                z: placement.pos[2],
                face: placement.face,
                is_kapula_arrival: false,
                entry: Value::Null,
            };
            let mut entity = crate::npc_entity(&npc);
            entity.entity_type = actor.kind.entity_type();
            if let Some(movement) = entity.movement_info.as_mut() {
                movement.server_time = now as i64;
            }
            entity.born_time_ms = born_time_ms as i64;
            entity.buff_data = buff_data;
            entity
        }
    }
}

/// The AOI entity handle of a scene actor. Scene actor UIDs live in their own
/// namespace, so the entity variant only follows the actor kind.
pub fn actor_aoi_entity(actor: &SceneActorInstance) -> aoi::Entity {
    match actor.kind {
        ActorKind::Monster => aoi::Entity::Monster(actor.uid as i64),
        ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => aoi::Entity::Npc(actor.uid as i64),
    }
}

/// AOI candidate for one shown actor.
pub fn actor_aoi_candidate(
    actor: &SceneActorInstance,
    placement: ActorPlacement,
) -> aoi::Candidate {
    aoi::Candidate {
        entity: actor_aoi_entity(actor),
        pos: placement.pos,
    }
}

/// Runs the shared AOI view/leave selection over scene actors only.
pub fn select_actor_aoi(
    previous: &HashSet<aoi::Entity>,
    actors: &[(&SceneActorInstance, ActorPlacement)],
    viewer: [f32; 3],
    reset: bool,
) -> aoi::Selection {
    let candidates: Vec<aoi::Candidate> = actors
        .iter()
        .map(|(actor, placement)| actor_aoi_candidate(actor, *placement))
        .collect();
    aoi::select_from(previous, &candidates, viewer, reset)
}

/// 31037 payload carrying actor snapshots that entered a viewer's AOI.
pub fn actor_aoi_enter_data(bases: Vec<EntityBase>, reset: bool) -> AoIViewChangeData {
    AoIViewChangeData {
        bases,
        b_reset: reset,
        ..Default::default()
    }
}

/// 31037 payload removing actor UIDs that left a viewer's AOI.
pub fn actor_aoi_leave_data(leave_aoi: Vec<u64>) -> AoIViewChangeData {
    AoIViewChangeData {
        leave_aoi,
        ..Default::default()
    }
}

/// Looks up the scene actor a 31037 entity id belongs to.
pub fn actor_for_aoi_entity(
    actors: &SceneActors,
    entity: aoi::Entity,
) -> Option<&SceneActorInstance> {
    let uid = match entity {
        aoi::Entity::Role(_) => return None,
        aoi::Entity::Monster(uid) | aoi::Entity::Npc(uid) => u64::try_from(uid).ok()?,
    };
    is_scene_actor_uid(uid).then(|| actors.get(uid)).flatten()
}

/// Buff changes on a kept actor (upstream `SetActorBuffsAsync`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorBuffChange {
    pub uid: u64,
    pub removed: Vec<i32>,
    pub added: Vec<i32>,
}

/// What a step transition created, kept/updated and destroyed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActorSync {
    pub created: Vec<SceneActorInstance>,
    pub removed: Vec<SceneActorInstance>,
    pub updated: Vec<ActorBuffChange>,
}

/// World-side actor lifecycle operations driven by [`SceneActors::sync_runtime`].
/// `LoopState` implements this in this module using its existing monster spawn
/// and scene broadcast functions; tests use an in-memory recorder.
pub trait SceneActorWorld {
    /// Materializes one newly shown actor and sends its AOI enter snapshot.
    fn actor_spawned(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
        buffs: &[ActorBuff],
    );

    /// Destroys one removed actor and sends its AOI leave.
    fn actor_destroyed(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
    );

    /// Applies/announces a kept actor's buff update (31104/31105/31048).
    fn actor_buffs_changed(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
        buffs: &[ActorBuff],
        delta: &ActorBuffDelta,
    );
}

/// Runtime entity state for one shown actor (placement, live buffs and birth time).
#[derive(Debug, Clone)]
struct ActorBody {
    placement: ActorPlacement,
    buffs: Vec<ActorBuff>,
    born_time_ms: u64,
}

/// The shown scene actors of one scripted attempt. Mirrors upstream
/// `SyncSceneActorsAsync`: same `(npc, point)` stays with its UID and only its
/// buffs change, absent actors are removed and retired, new specs get a UID
/// from the scene-actor namespace. Validation is atomic: a failed sync leaves
/// the active set and serial unchanged.
#[derive(Debug, Default, Clone)]
pub struct SceneActors {
    next_serial: u64,
    active: Vec<SceneActorInstance>,
    retired: HashSet<u64>,
    /// Runtime body state filled by [`SceneActors::sync_runtime`].
    bodies: HashMap<u64, ActorBody>,
}

impl SceneActors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> &[SceneActorInstance] {
        &self.active
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_runtime_actor(
        &mut self,
        spec: SceneActor,
        placement: ActorPlacement,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<SceneActorInstance> {
        let resolved = validate_actors(&[spec], resolver)?.remove(0);
        if !placement.pos.iter().all(|value| value.is_finite()) || !placement.face.is_finite() {
            return None;
        }
        let uid = self.allocate_uid()?;
        let instance = SceneActorInstance {
            uid,
            id: resolved.id,
            kind: resolved.kind,
            buffs: resolved.buffs.clone(),
            offset: resolved.offset,
        };
        let mut buffs = Vec::new();
        apply_actor_buff_change(
            &mut buffs,
            &ActorBuffChange {
                uid,
                removed: Vec::new(),
                added: resolved.buffs,
            },
            uid as i64,
            resolver,
            buff_serial,
            now,
        );
        self.bodies.insert(
            uid,
            ActorBody {
                placement,
                buffs: buffs.clone(),
                born_time_ms: now,
            },
        );
        self.active.push(instance.clone());
        world.actor_spawned(scene, instance_id, &instance, placement, &buffs);
        Some(instance)
    }

    pub(crate) fn remove_runtime_actor(
        &mut self,
        uid: u64,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
    ) -> Option<(SceneActorInstance, ActorPlacement)> {
        let index = self.active.iter().position(|actor| actor.uid == uid)?;
        let actor = self.active.remove(index);
        let placement = self.bodies.remove(&uid)?.placement;
        self.retired.insert(uid);
        world.actor_destroyed(scene, instance_id, &actor, placement);
        Some((actor, placement))
    }

    pub fn get(&self, uid: u64) -> Option<&SceneActorInstance> {
        self.active.iter().find(|actor| actor.uid == uid)
    }

    /// A removed actor's UID: stale 32700 interactions are echoed as done but
    /// count for nothing (upstream `RetiredActors`).
    pub fn is_retired(&self, uid: u64) -> bool {
        self.retired.contains(&uid)
    }

    /// Placement stored for a runtime-synced actor.
    pub fn placement(&self, uid: u64) -> Option<ActorPlacement> {
        self.bodies.get(&uid).map(|body| body.placement)
    }

    /// Live runtime buffs stored for a runtime-synced actor.
    pub fn buffs(&self, uid: u64) -> Option<&[ActorBuff]> {
        self.bodies.get(&uid).map(|body| body.buffs.as_slice())
    }

    fn allocate_uid(&mut self) -> Option<u64> {
        let serial = self.next_serial.checked_add(1)?;
        if serial >= SCENE_ACTOR_UID_BASE {
            return None;
        }
        self.next_serial = serial;
        Some(SCENE_ACTOR_UID_BASE | serial)
    }

    /// Shows exactly `wanted`; `None` when any spec fails validation, with no
    /// state change.
    pub fn sync(
        &mut self,
        wanted: &[SceneActor],
        resolver: &impl ActorResolver,
    ) -> Option<ActorSync> {
        let resolved = validate_actors(wanted, resolver)?;
        self.sync_resolved(resolved)
    }

    /// Atomic core of [`SceneActors::sync`] after validation succeeded.
    fn sync_resolved(&mut self, resolved: Vec<ResolvedActor>) -> Option<ActorSync> {
        let matched = self
            .active
            .iter()
            .filter(|existing| resolved.iter().any(|spec| spec.id == existing.id))
            .count();
        let new_count = resolved.len() - matched;
        if self.next_serial.checked_add(new_count as u64)? >= SCENE_ACTOR_UID_BASE {
            return None;
        }

        let mut result = ActorSync::default();
        let mut remaining = resolved;
        let mut next_active = Vec::with_capacity(self.active.len() + new_count);

        for existing in self.active.drain(..) {
            if let Some(position) = remaining.iter().position(|spec| spec.id == existing.id) {
                let spec = remaining.remove(position);
                let removed: Vec<i32> = existing
                    .buffs
                    .iter()
                    .filter(|buff| !spec.buffs.contains(buff))
                    .copied()
                    .collect();
                let added: Vec<i32> = spec
                    .buffs
                    .iter()
                    .filter(|buff| !existing.buffs.contains(buff))
                    .copied()
                    .collect();
                let mut kept = existing;
                if !removed.is_empty() || !added.is_empty() {
                    kept.buffs = spec.buffs;
                    result.updated.push(ActorBuffChange {
                        uid: kept.uid,
                        removed,
                        added,
                    });
                }
                next_active.push(kept);
            } else {
                self.retired.insert(existing.uid);
                self.bodies.remove(&existing.uid);
                result.removed.push(existing);
            }
        }

        for spec in remaining {
            let uid = self.allocate_uid()?;
            let instance = SceneActorInstance {
                uid,
                id: spec.id,
                kind: spec.kind,
                buffs: spec.buffs,
                offset: spec.offset,
            };
            result.created.push(instance.clone());
            next_active.push(instance);
        }

        self.active = next_active;
        Some(result)
    }

    /// Checks the complete sync, including UID capacity, without changing state.
    /// Used by the two-phase mechanics adapter before any earlier effect runs.
    pub(crate) fn can_sync_runtime(
        &self,
        wanted: &[SceneActor],
        resolver: &impl ActorResolver,
    ) -> bool {
        let Some(resolved) = validate_actors(wanted, resolver) else {
            return false;
        };
        if resolved
            .iter()
            .any(|spec| resolver.placement(spec.id.point, spec.offset).is_none())
        {
            return false;
        }
        if self.active.iter().any(|existing| {
            self.bodies
                .get(&existing.uid)
                .map(|body| body.placement)
                .or_else(|| resolver.placement(existing.point(), existing.offset))
                .is_none()
        }) {
            return false;
        }
        self.clone().sync_resolved(resolved).is_some()
    }

    fn set_placement(&mut self, uid: u64, placement: ActorPlacement) {
        if let Some(body) = self.bodies.get_mut(&uid) {
            body.placement = placement;
        }
    }

    /// Moves one live runtime actor after validating its finite placement.
    pub(crate) fn move_runtime_actor(
        &mut self,
        uid: u64,
        placement: ActorPlacement,
    ) -> Option<ActorPlacement> {
        if !placement.pos.iter().all(|value| value.is_finite())
            || !placement.face.is_finite()
            || !self.bodies.contains_key(&uid)
        {
            return None;
        }
        let body = self.bodies.get_mut(&uid)?;
        let previous = body.placement;
        body.placement = placement;
        Some(previous)
    }

    /// Clears a live actor's authored and runtime buffs through the normal
    /// actor buff delta path.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clear_runtime_buffs(
        &mut self,
        uid: u64,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<ActorBuffDelta> {
        let actor = self.get(uid)?.clone();
        let body = self.bodies.get(&uid)?;
        let placement = body.placement;
        let removed = body
            .buffs
            .iter()
            .map(|buff| buff.config_id)
            .collect::<Vec<_>>();
        if removed.is_empty() && actor.buffs.is_empty() {
            return Some(ActorBuffDelta::default());
        }
        let mut next = self.clone();
        next.active
            .iter_mut()
            .find(|candidate| candidate.uid == uid)?
            .buffs
            .clear();
        let body = next.bodies.get_mut(&uid)?;
        let delta = apply_actor_buff_change(
            &mut body.buffs,
            &ActorBuffChange {
                uid,
                removed,
                added: Vec::new(),
            },
            uid as i64,
            resolver,
            buff_serial,
            now,
        );
        let buffs = body.buffs.clone();
        *self = next;
        world.actor_buffs_changed(scene, instance_id, &actor, placement, &buffs, &delta);
        Some(delta)
    }

    /// Re-creates one actor at its current placement with a fresh UID and no
    /// buffs, matching upstream `ReshowCarrierAsync`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn res_show_runtime_actor(
        &mut self,
        uid: u64,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        now: u64,
    ) -> Option<SceneActorInstance> {
        let index = self.active.iter().position(|actor| actor.uid == uid)?;
        let old = self.active[index].clone();
        let placement = self.bodies.get(&uid)?.placement;
        let mut next = self.clone();
        next.retired.insert(uid);
        next.bodies.remove(&uid);
        next.active.remove(index);
        let new_uid = next.allocate_uid()?;
        let mut shown = old.clone();
        shown.uid = new_uid;
        shown.buffs.clear();
        next.active.push(shown.clone());
        next.bodies.insert(
            new_uid,
            ActorBody {
                placement,
                buffs: Vec::new(),
                born_time_ms: now,
            },
        );
        *self = next;
        world.actor_destroyed(scene, instance_id, &old, placement);
        world.actor_spawned(scene, instance_id, &shown, placement, &[]);
        Some(shown)
    }

    /// Validates, materializes, updates and destroys actors atomically at the
    /// model level. Every placement is preflighted before [`SceneActors`] state
    /// or `buff_serial` changes; a validation/placement failure emits no world
    /// effects and leaves active actors, retired UIDs, bodies and serial intact.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_runtime(
        &mut self,
        wanted: &[SceneActor],
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<ActorSync> {
        self.sync_runtime_with_placements(
            wanted,
            &HashMap::new(),
            resolver,
            world,
            scene,
            instance_id,
            buff_serial,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_runtime_with_placements(
        &mut self,
        wanted: &[SceneActor],
        placements: &HashMap<ActorId, ActorPlacement>,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<ActorSync> {
        let resolved = validate_actors(wanted, resolver)?;

        let mut spec_placements = HashMap::with_capacity(resolved.len());
        for spec in &resolved {
            let placement = placements
                .get(&spec.id)
                .copied()
                .or_else(|| resolver.placement(spec.id.point, spec.offset))?;
            if !placement.pos.iter().all(|value| value.is_finite()) || !placement.face.is_finite() {
                return None;
            }
            spec_placements.insert(spec.id, placement);
        }

        // Preflight every existing actor that survives or leaves so no
        // placement lookup can fail after state mutation.
        let mut existing_placements = HashMap::with_capacity(self.active.len());
        for existing in &self.active {
            let placement = self
                .bodies
                .get(&existing.uid)
                .map(|body| body.placement)
                .or_else(|| resolver.placement(existing.point(), existing.offset))?;
            existing_placements.insert(existing.uid, placement);
        }
        let legacy_buffs: HashMap<u64, Vec<i32>> = self
            .active
            .iter()
            .filter(|actor| !self.bodies.contains_key(&actor.uid))
            .map(|actor| (actor.uid, actor.buffs.clone()))
            .collect();

        let sync = self.sync_resolved(resolved)?;

        for actor in &sync.removed {
            if let Some(placement) = existing_placements.get(&actor.uid).copied() {
                world.actor_destroyed(scene, instance_id, actor, placement);
            }
        }

        for actor in &sync.created {
            let Some(&placement) = spec_placements.get(&actor.id) else {
                continue;
            };
            let mut buffs = Vec::new();
            let init = ActorBuffChange {
                uid: actor.uid,
                removed: Vec::new(),
                added: actor.buffs.clone(),
            };
            apply_actor_buff_change(
                &mut buffs,
                &init,
                actor.uid as i64,
                resolver,
                buff_serial,
                now,
            );
            self.bodies.insert(
                actor.uid,
                ActorBody {
                    placement,
                    buffs: buffs.clone(),
                    born_time_ms: now,
                },
            );
            world.actor_spawned(scene, instance_id, actor, placement, &buffs);
        }

        for change in &sync.updated {
            let Some(actor) = self.get(change.uid).cloned() else {
                continue;
            };
            let Some(placement) = existing_placements
                .get(&change.uid)
                .copied()
                .or_else(|| spec_placements.get(&actor.id).copied())
            else {
                continue;
            };
            let body = self.bodies.entry(change.uid).or_insert_with(|| {
                let mut buffs = Vec::new();
                if let Some(old) = legacy_buffs.get(&change.uid) {
                    let init = ActorBuffChange {
                        uid: change.uid,
                        removed: Vec::new(),
                        added: old.clone(),
                    };
                    apply_actor_buff_change(
                        &mut buffs,
                        &init,
                        change.uid as i64,
                        resolver,
                        buff_serial,
                        now,
                    );
                }
                ActorBody {
                    placement,
                    buffs,
                    born_time_ms: now,
                }
            });
            let delta = apply_actor_buff_change(
                &mut body.buffs,
                change,
                change.uid as i64,
                resolver,
                buff_serial,
                now,
            );
            let buffs = self
                .bodies
                .get(&change.uid)
                .map(|body| body.buffs.clone())
                .unwrap_or_default();
            world.actor_buffs_changed(scene, instance_id, &actor, placement, &buffs, &delta);
        }

        Some(sync)
    }

    /// Adds one validated runtime buff to a live actor. The actor's authored buff
    /// list is updated too, so the next step sync removes the transient reaction
    /// buff through the normal delta path. Missing runtime bodies, unknown buffs
    /// and absent actors fail closed without changing state or emitting packets.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_runtime_buff(
        &mut self,
        uid: u64,
        config_id: i32,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<ActorBuffDelta> {
        if config_id <= 0 || !resolver.has_buff(config_id) {
            return None;
        }
        let index = self.active.iter().position(|actor| actor.uid == uid)?;
        let body = self.bodies.get(&uid)?;
        if body
            .buffs
            .iter()
            .any(|buff| buff.config_id == config_id && buff.is_live(now))
        {
            return Some(ActorBuffDelta::default());
        }
        let placement = body.placement;
        let mut next = self.clone();
        let actor = next.active.get_mut(index)?;
        if !actor.buffs.contains(&config_id) {
            actor.buffs.push(config_id);
        }
        let change = ActorBuffChange {
            uid,
            removed: Vec::new(),
            added: vec![config_id],
        };
        let body = next.bodies.get_mut(&uid)?;
        let delta = apply_actor_buff_change(
            &mut body.buffs,
            &change,
            uid as i64,
            resolver,
            buff_serial,
            now,
        );
        let actor = next.active[index].clone();
        let buffs = next.bodies[&uid].buffs.clone();
        *self = next;
        world.actor_buffs_changed(scene, instance_id, &actor, placement, &buffs, &delta);
        Some(delta)
    }

    /// Replays one runtime buff with upstream `ReplayBuffAsync` semantics:
    /// remove every live row with the same config, announce that snapshot, then
    /// add a fresh row and announce it again. Other configs stay in place. The
    /// two snapshots are computed before committing so validation failures leave
    /// actor state and the buff serial untouched.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replay_runtime_buff(
        &mut self,
        uid: u64,
        config_id: i32,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
        buff_serial: &mut i64,
        now: u64,
    ) -> Option<ActorBuffDelta> {
        if config_id <= 0 || !resolver.has_buff(config_id) {
            return None;
        }
        let index = self.active.iter().position(|actor| actor.uid == uid)?;
        let placement = self.bodies.get(&uid)?.placement;
        let mut next = self.clone();
        let actor = next.active.get_mut(index)?;
        if !actor.buffs.contains(&config_id) {
            actor.buffs.push(config_id);
        }
        let actor = actor.clone();
        let body = next.bodies.get_mut(&uid)?;
        let mut removal = ActorBuffDelta::default();
        body.buffs.retain(|buff| {
            if buff.config_id == config_id {
                removal.removed_guids.push(buff.guid);
                false
            } else {
                true
            }
        });
        if removal.removed_guids.is_empty() {
            return self.apply_runtime_buff(
                uid,
                config_id,
                resolver,
                world,
                scene,
                instance_id,
                buff_serial,
                now,
            );
        }
        let remaining = body.buffs.clone();
        let addition = apply_actor_buff_change(
            &mut body.buffs,
            &ActorBuffChange {
                uid,
                removed: Vec::new(),
                added: vec![config_id],
            },
            uid as i64,
            resolver,
            buff_serial,
            now,
        );
        let full = body.buffs.clone();
        *self = next;
        world.actor_buffs_changed(scene, instance_id, &actor, placement, &remaining, &removal);
        world.actor_buffs_changed(scene, instance_id, &actor, placement, &full, &addition);
        removal.added = addition.added;
        removal.removed_guids.extend(addition.removed_guids);
        Some(removal)
    }

    /// Removes and retires every shown actor, announcing their AOI leave.
    pub fn destroy_runtime(
        &mut self,
        resolver: &impl ActorResolver,
        world: &mut impl SceneActorWorld,
        scene: i64,
        instance_id: i64,
    ) -> Vec<SceneActorInstance> {
        let placements: Vec<(SceneActorInstance, Option<ActorPlacement>)> = self
            .active
            .iter()
            .map(|actor| {
                let placement = self
                    .bodies
                    .get(&actor.uid)
                    .map(|body| body.placement)
                    .or_else(|| resolver.placement(actor.point(), actor.offset));
                (actor.clone(), placement)
            })
            .collect();
        let removed = self.destroy_all();
        for (actor, placement) in placements {
            if let Some(placement) = placement {
                world.actor_destroyed(scene, instance_id, &actor, placement);
            }
        }
        removed
    }

    /// Builds the snapshot for a runtime-synced actor using its stored
    /// placement and live buff list.
    pub fn entity_snapshot(
        &self,
        actor: &SceneActorInstance,
        profile: &ActorEntityProfile,
        now: u64,
    ) -> Option<EntityBase> {
        let body = self.bodies.get(&actor.uid)?;
        let buffs: Vec<BuffInfo> = body
            .buffs
            .iter()
            .filter(|buff| buff.is_live(now))
            .map(ActorBuff::wire)
            .collect();
        Some(actor_entity_snapshot(
            actor,
            body.placement,
            profile,
            &buffs,
            body.born_time_ms,
            now,
        ))
    }

    /// Removes and retires every shown actor (scene settle/leave/close).
    pub fn destroy_all(&mut self) -> Vec<SceneActorInstance> {
        for actor in &self.active {
            self.retired.insert(actor.uid);
        }
        self.bodies.clear();
        std::mem::take(&mut self.active)
    }

    /// Classifies a 32700 `npc_uid` for scene-actor dispatch. `None` means the
    /// UID is outside the scene-actor namespace and belongs to normal world NPCs.
    pub fn classify_interaction_uid(&self, uid: i64) -> Option<ActorInteractionTarget> {
        let uid = u64::try_from(uid).ok()?;
        if !is_scene_actor_uid(uid) {
            return None;
        }
        if let Some(actor) = self.get(uid) {
            Some(ActorInteractionTarget::Active(actor.clone()))
        } else if self.is_retired(uid) {
            Some(ActorInteractionTarget::Retired)
        } else {
            Some(ActorInteractionTarget::Missing)
        }
    }

    /// Handles 32700 on a scene-actor UID. `None` means the request is not for a
    /// scene actor and the normal NPC path must run. Retired actors echo success
    /// with no message/effect (`RetiredActors`), matching upstream's stale-click
    /// disposition while never triggering a dungeon message or travel.
    pub fn handle_interaction(
        &self,
        req: &NpcInteractionReq,
        data: &GameData,
        now: u64,
    ) -> Option<ActorInteractionResult> {
        let target = self.classify_interaction_uid(req.npc_uid)?;
        Some(match target {
            ActorInteractionTarget::Retired => ActorInteractionResult {
                response: retired_interaction_response(req),
                active: None,
                message: None,
            },
            ActorInteractionTarget::Missing => ActorInteractionResult {
                response: NpcInteractionRsp {
                    result: crate::npc::ERROR_NPC_MISSING,
                    req: Some(*req),
                },
                active: None,
                message: None,
            },
            ActorInteractionTarget::Active(actor) => {
                let result = self.validate_active_interaction(&actor, req, data, now);
                let message = if result == 0 {
                    interaction_dungeon_message(data, req.interaction_id)
                } else {
                    None
                };
                ActorInteractionResult {
                    response: NpcInteractionRsp {
                        result,
                        req: Some(*req),
                    },
                    active: Some(actor),
                    message,
                }
            }
        })
    }

    fn live_buff_configs(&self, actor: &SceneActorInstance, now: u64) -> Vec<i32> {
        match self.bodies.get(&actor.uid) {
            Some(body) => body
                .buffs
                .iter()
                .filter(|buff| buff.is_live(now))
                .map(|buff| buff.config_id)
                .collect(),
            None => actor.buffs.clone(),
        }
    }

    fn validate_active_interaction(
        &self,
        actor: &SceneActorInstance,
        req: &NpcInteractionReq,
        data: &GameData,
        now: u64,
    ) -> i32 {
        let Some(row) = data.row("NPCConfig", i64::from(actor.npc())) else {
            return crate::npc::ERROR_NPC_MISSING;
        };
        let allowed = row
            .get("_iInteractID")
            .and_then(Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .any(|id| ro3_data::int_value(id) == Some(i64::from(req.interaction_id)))
            });
        if !allowed {
            return crate::npc::ERROR_NPC_PARAMETER;
        }
        let condition = data
            .row("NPCInteractConfig", i64::from(req.interaction_id))
            .map(|row| ro3_data::int(row, "_iNPCCondition"))
            .unwrap_or(0);
        if condition != 0 && !actor_condition_holds(self, actor, condition, data, now) {
            return crate::npc::ERROR_NPC_PARAMETER;
        }
        0
    }
}

/// What a 32700 UID names inside the scene-actor namespace.
#[derive(Debug, Clone, PartialEq)]
pub enum ActorInteractionTarget {
    Active(SceneActorInstance),
    Retired,
    Missing,
}

/// Result of handling a 32700 that belongs to a scene actor.
#[derive(Debug, Clone, PartialEq)]
pub struct ActorInteractionResult {
    pub response: NpcInteractionRsp,
    pub active: Option<SceneActorInstance>,
    pub message: Option<i64>,
}

/// Stale/retired actor UIDs are echoed as success with no effect.
pub fn retired_interaction_response(req: &NpcInteractionReq) -> NpcInteractionRsp {
    NpcInteractionRsp {
        result: 0,
        req: Some(*req),
    }
}

/// Applies added/removed BuffConfig ids to one actor's live buff list. Unchanged
/// buffs keep their GUID; an added buff that reuses a `BuffConfig._iBuffID` group
/// replaces the old row and reports its removed GUID.
pub fn apply_actor_buff_change(
    buffs: &mut Vec<ActorBuff>,
    change: &ActorBuffChange,
    source_id: i64,
    resolver: &impl ActorResolver,
    serial: &mut i64,
    _now: u64,
) -> ActorBuffDelta {
    let mut delta = ActorBuffDelta::default();
    for config_id in &change.removed {
        let mut index = 0;
        while index < buffs.len() {
            if buffs[index].config_id == *config_id {
                let gone = buffs.remove(index);
                delta.removed_guids.push(gone.guid);
            } else {
                index += 1;
            }
        }
    }
    for config_id in &change.added {
        if *config_id <= 0 {
            continue;
        }
        let group = resolver.buff_group(*config_id).filter(|group| *group > 0);
        let mut index = 0;
        while index < buffs.len() {
            let same_config = buffs[index].config_id == *config_id;
            let same_group = group.is_some()
                && group
                    == resolver
                        .buff_group(buffs[index].config_id)
                        .filter(|group| *group > 0);
            if same_config || same_group {
                let gone = buffs.remove(index);
                delta.removed_guids.push(gone.guid);
            } else {
                index += 1;
            }
        }
        *serial = (*serial).saturating_add(1);
        let buff = ActorBuff {
            guid: *serial,
            config_id: *config_id,
            expire_ms: 0,
            duration_ms: 0,
            pile: 1,
            source_id,
        };
        delta.added.push(buff.clone());
        buffs.push(buff);
    }
    delta
}

fn actor_condition_holds(
    actors: &SceneActors,
    actor: &SceneActorInstance,
    condition: i64,
    data: &GameData,
    now: u64,
) -> bool {
    let Some(row) = data.row("LC_ConditionList", condition) else {
        return false;
    };
    let Some(subs) = row.get("m_kSubConditionList").and_then(Value::as_array) else {
        return true;
    };
    let live = actors.live_buff_configs(actor, now);
    for sub in subs {
        let values = sub
            .get("m_kData")
            .and_then(Value::as_array)
            .or_else(|| sub.as_array());
        let Some(values) = values else {
            continue;
        };
        let kind = values.first().and_then(ro3_data::number).unwrap_or(0.0) as i64;
        let param = values.get(1).and_then(ro3_data::number).unwrap_or(0.0) as i64;
        let inverse = sub
            .get("m_bInverse")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if values.is_empty() {
            continue;
        }
        // 1004 CheckHaveBuff: the actor carries a BuffConfig group (`_iBuffID`).
        let open = match kind {
            1004 => live.iter().any(|config_id| {
                data.row("BuffConfig", i64::from(*config_id))
                    .is_some_and(|buff| ro3_data::int(buff, "_iBuffID") == param)
            }),
            _ => false,
        };
        if open == inverse {
            return false;
        }
    }
    true
}

/// Extracts the one server-hosted action 210 dungeon message id from an
/// interaction. Multiple distinct action-210 messages are ambiguous and fail
/// closed rather than picking the first row order.
pub(crate) fn interaction_dungeon_message(data: &GameData, interaction_id: i32) -> Option<i64> {
    let row = data.row("NPCInteractConfig", i64::from(interaction_id))?;
    let actions = row
        .get("_kEXECAction")
        .or_else(|| row.get("_iEXECAction"))?
        .as_array()?;
    if !actions.iter().any(|action| action.is_array()) {
        return (actions.first().and_then(ro3_data::int_value) == Some(210))
            .then(|| actions.get(1).and_then(ro3_data::int_value))
            .flatten();
    }
    let mut message = None;
    for action in actions {
        let Some(parts) = action.as_array() else {
            continue;
        };
        if parts.first().and_then(ro3_data::int_value) != Some(210) {
            continue;
        }
        let next = parts.get(1).and_then(ro3_data::int_value)?;
        if message.is_some_and(|existing| existing != next) {
            return None;
        }
        message = Some(next);
    }
    message
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Region,
    Point,
    Plot,
    Message,
}

#[derive(Debug, Clone)]
pub struct Trigger {
    pub kind: TriggerKind,
    pub id: i64,
    pub radius: f32,
    /// `{interaction: id}` is a completion rule, not a dungeon message. It is
    /// carried as `Message + interaction = true` until `lib.rs` has a distinct
    /// interaction dispatch arm; keeping the existing enum shape avoids making
    /// this helper file depend on an unwired exhaustive match in `lib.rs`.
    pub interaction: bool,
}

impl Trigger {
    pub fn is_interaction(&self) -> bool {
        self.interaction
    }

    fn same_rule_as(&self, other: &Self) -> bool {
        // Both interaction and dungeon-message rules use `TriggerKind::Message`
        // on the wire-facing enum. Reusing the same numeric id for both would
        // make the existing `lib.rs::script_trigger` dispatch ambiguous.
        self.kind == other.kind && self.id == other.id
    }
}

/// Result of matching one already-reached trigger against a step. Spatial
/// checks remain the caller's job; this helper only classifies trigger identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptedTriggerMatch {
    Complete(usize),
    Ignore,
}

/// Only message ignores are evidenced by the reconstructed shell games. Other
/// ignore kinds remain fail-closed instead of inferring spatial/plot semantics.
pub fn validate_ignore_triggers(ignore: &[Trigger]) -> bool {
    ignore
        .iter()
        .all(|trigger| trigger.kind == TriggerKind::Message && !trigger.interaction)
}

/// Matches a successful NPC interaction id against a step's authored
/// `{interaction: id}` completion rules. Duplicate authored ids fail closed.
/// `lib.rs` must call this from the successful normal-NPC interaction path;
/// dungeon messages continue to use [`match_scripted_trigger`].
pub fn match_scripted_interaction(step: &ScriptedStep, interaction_id: i32) -> Option<usize> {
    if interaction_id <= 0 {
        return None;
    }
    let mut matches = step.complete.iter().enumerate().filter(|(_, trigger)| {
        trigger.interaction
            && trigger.kind == TriggerKind::Message
            && trigger.id == i64::from(interaction_id)
    });
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

/// Matches completion before ignore without inventing precedence for an
/// ambiguous trigger: an id present in both lists fails closed as `None`.
/// Interaction completions are deliberately excluded; they are matched by
/// [`match_scripted_interaction`] after NPC validation succeeds.
pub fn match_scripted_trigger(
    step: &ScriptedStep,
    kind: TriggerKind,
    id: i64,
) -> Option<ScriptedTriggerMatch> {
    if !validate_ignore_triggers(&step.ignore) {
        return None;
    }
    let complete = step
        .complete
        .iter()
        .position(|trigger| !trigger.interaction && trigger.kind == kind && trigger.id == id);
    let ignored = step
        .ignore
        .iter()
        .any(|trigger| trigger.kind == kind && trigger.id == id);
    match (complete, ignored) {
        (Some(index), false) => Some(ScriptedTriggerMatch::Complete(index)),
        (None, true) => Some(ScriptedTriggerMatch::Ignore),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct FightSpawn {
    pub npc: i32,
    pub point: i64,
    pub route: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ScriptedStep {
    pub quest: i64,
    pub stage: String,
    pub story: i64,
    pub complete: Vec<Trigger>,
    pub ignore: Vec<Trigger>,
    pub actors: Vec<SceneActor>,
    pub companions: Vec<SceneActor>,
    pub teleport_after: i64,
    pub fight: Vec<FightSpawn>,
    pub mechanics: StepMechanics,
    pub all: bool,
    pub hold_after_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ScriptedScene {
    pub id: i64,
    pub name: String,
    pub steps: Vec<ScriptedStep>,
    pub continues_to: i64,
}

impl ScriptedScene {
    pub fn has_step_guides(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.mechanics.guides.is_some())
    }

    /// The authored delay between the terminal completion and scene transition.
    pub fn continue_after_ms(&self) -> u64 {
        let authored = self
            .steps
            .last()
            .map_or(0, |step| step.mechanics.clear_policy.continue_after_ms);
        if authored > 0 {
            authored
        } else if self.continues_to > 0 {
            3_000
        } else {
            0
        }
    }

    /// Whether the reconstruction explicitly authors normal post-clear ejection.
    pub fn leaves_after_clear(&self) -> bool {
        self.steps
            .last()
            .is_some_and(|step| step.mechanics.clear_policy.leaves_after_clear)
    }

    pub fn clear_policy(&self) -> SceneClearPolicy {
        self.steps
            .last()
            .map_or(Default::default(), |step| step.mechanics.clear_policy)
    }

    /// The current step's authored routes. Settlement returns an empty list so
    /// the client removes the arrows; the caller decides whether the scene has
    /// any routes and is eligible for solo guide arrows.
    pub fn guide_routes(&self, step: usize, settled: bool) -> Option<Vec<i64>> {
        if settled {
            return Some(Vec::new());
        }
        if !self.has_step_guides() {
            return None;
        }
        Some(
            self.steps
                .get(step)?
                .mechanics
                .guides
                .clone()
                .unwrap_or_default(),
        )
    }
}

/// A scheduled scene transition. The target comes from `continuesTo`, with the
/// legacy 1000201 mapping retained by the world adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneContinuation {
    pub instance_id: i64,
    pub from_scene: i64,
    pub to_scene: i64,
    pub due_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct ScriptedCatalog {
    scenes: HashMap<i64, ScriptedScene>,
    rejected: HashSet<i64>,
}

impl ScriptedCatalog {
    pub fn load() -> Self {
        let value: Value = serde_json::from_str(include_str!("scripted_scenes.json"))
            .expect("embedded scripted scene reconstruction is valid JSON");
        let mut catalog = Self::default();
        for (id, scene) in value["scenes"].as_object().into_iter().flatten() {
            let Some(id) = id.parse().ok() else {
                continue;
            };
            if let Some(scene) = parse_scene(Some(id), scene) {
                catalog.scenes.insert(scene.id, scene);
            } else {
                catalog.rejected.insert(id);
            }
        }
        catalog
    }

    pub fn get(&self, scene: i64) -> Option<&ScriptedScene> {
        self.scenes.get(&scene)
    }

    /// A reconstructed scene whose rules are not implemented must not fall back to waves.
    pub fn is_rejected(&self, scene: i64) -> bool {
        self.rejected.contains(&scene)
    }

    pub fn len(&self) -> usize {
        self.scenes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scenes.is_empty()
    }
}

pub(crate) struct LoopActorResolver<'a> {
    pub(crate) world_data: &'a ro3_data::WorldData,
    pub(crate) scene: i64,
}

impl ActorResolver for LoopActorResolver<'_> {
    fn npc_type(&self, npc: i32) -> Option<i64> {
        self.world_data
            .data()
            .row("NPCConfig", i64::from(npc))
            .map(|row| ro3_data::int(row, "_iNPCType"))
    }

    fn has_point(&self, point: i64) -> bool {
        self.world_data.map(self.scene).points.contains_key(&point)
    }

    fn has_guide_route(&self, route: i64) -> bool {
        self.world_data
            .map(self.scene)
            .guide_paths
            .contains_key(&route)
    }

    fn has_buff(&self, buff: i32) -> bool {
        self.world_data
            .data()
            .row("BuffConfig", i64::from(buff))
            .is_some()
    }

    fn placement(&self, point: i64, offset: [f32; 2]) -> Option<ActorPlacement> {
        let point = *self.world_data.map(self.scene).points.get(&point)?;
        actor_placement(point, offset)
    }

    fn buff_duration_ms(&self, buff: i32) -> Option<i64> {
        self.world_data
            .data()
            .row("BuffConfig", i64::from(buff))
            .map(|row| ro3_data::int(row, "_iTime"))
    }

    fn buff_group(&self, buff: i32) -> Option<i64> {
        self.world_data
            .data()
            .row("BuffConfig", i64::from(buff))
            .map(|row| ro3_data::int(row, "_iBuffID"))
    }

    fn has_chat(&self, chat: i32) -> bool {
        self.world_data
            .data()
            .row("ChatConfig", i64::from(chat))
            .is_some()
    }

    fn has_skill(&self, skill: i32) -> bool {
        self.world_data
            .data()
            .row("SkillConfig", i64::from(skill))
            .is_some()
    }

    fn chat_time_ms(&self, chat: i32) -> Option<u64> {
        let row = self.world_data.data().row("ChatConfig", i64::from(chat))?;
        u64::try_from(row.get("_iTime")?.as_i64()?).ok()
    }

    fn scene_point(&self, point: i64) -> Option<MapPoint> {
        self.world_data.map(self.scene).points.get(&point).copied()
    }

    fn npc_speed_cm(&self, npc: i32) -> Option<i32> {
        ro3_data::MonsterTemplate::resolve(self.world_data.data(), npc)
            .map(|template| template.speed_cm)
    }
}

fn actor_active_buff(buff: &ActorBuff) -> crate::ActiveBuff {
    crate::ActiveBuff {
        guid: buff.guid,
        config_id: buff.config_id,
        expire_ms: buff.expire_ms,
        duration_ms: buff.duration_ms,
        pile: buff.pile,
        source_id: buff.source_id,
        shield: 0,
        state: 0,
        periodic_source: None,
        cooked_food_attribute: None,
        next_periodic_ms: 0,
    }
}

impl SceneActorWorld for LoopState {
    fn actor_spawned(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
        buffs: &[ActorBuff],
    ) {
        let now = crate::now_ms();
        match actor.kind {
            ActorKind::Monster => {
                let Some(template) = self.monster_template(actor.npc()) else {
                    return;
                };
                let spawn_point = ro3_data::SpawnPoint {
                    id: i32::try_from(actor.point()).unwrap_or(0),
                    x: placement.pos[0],
                    y: placement.pos[1],
                    z: placement.pos[2],
                    face: placement.face,
                    config_id: actor.npc(),
                };
                // Reuse the normal spawn path (template boss skills, MVP marker,
                // scene/instance ownership) and then rekey the unit into the
                // stable scene-actor UID namespace.
                let mut unit = self.spawn_monster(scene, instance_id, template, spawn_point, -1, 0);
                let world_uid = unit.uid;
                unit.uid = actor.uid as i64;
                unit.buffs = buffs.iter().map(actor_active_buff).collect();
                {
                    let data = self.world_data.data();
                    let data = data.as_ref();
                    let sheet = crate::monster_stat_sheet(data, &unit, now);
                    unit.combat = crate::monster_combat(&sheet);
                    unit.control = crate::unit_control(data, &unit.buffs, now);
                }
                self.monsters.remove(&world_uid);
                if instance_id == 0 {
                    if let Some(units) = self.scene_monsters.get_mut(&scene) {
                        units.remove(&world_uid);
                        units.insert(unit.uid);
                    }
                } else if let Some(units) = self.instance_monsters.get_mut(&instance_id) {
                    units.remove(&world_uid);
                    units.insert(unit.uid);
                }
                let snapshot = crate::monster_entity(&unit, now);
                self.monsters.insert(unit.uid, unit);
                self.send_actor_aoi_enter(
                    scene,
                    instance_id,
                    placement.pos,
                    snapshot,
                    Some(actor_aoi_entity(actor)),
                );
            }
            ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
                let Some(profile) = actor_entity_profile(self.world_data.data().as_ref(), actor)
                else {
                    return;
                };
                let wire: Vec<BuffInfo> = buffs.iter().map(ActorBuff::wire).collect();
                let snapshot = actor_entity_snapshot(actor, placement, &profile, &wire, now, now);
                self.send_actor_aoi_enter(scene, instance_id, placement.pos, snapshot, None);
            }
        }
    }

    fn actor_destroyed(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
    ) {
        let entity = actor_aoi_entity(actor);
        if actor.kind == ActorKind::Monster {
            let uid = actor.uid as i64;
            if let Some(unit) = self.monsters.remove(&uid) {
                if unit.instance_id == 0 {
                    if let Some(units) = self.scene_monsters.get_mut(&scene) {
                        units.remove(&uid);
                    }
                } else if let Some(units) = self.instance_monsters.get_mut(&unit.instance_id) {
                    units.remove(&uid);
                }
            }
        }
        let tracked: Vec<u64> = self
            .aoi
            .iter()
            .filter(|(_, visible)| visible.contains(&entity))
            .map(|(session_id, _)| *session_id)
            .collect();
        for visible in self.aoi.values_mut() {
            visible.remove(&entity);
        }
        let mut viewers = self.actor_viewers(scene, instance_id, placement.pos, aoi::LEAVE_RADIUS);
        for session_id in tracked {
            let eligible = self
                .sessions
                .get(&session_id)
                .and_then(|session| session.role.as_ref())
                .is_some_and(|role| !role.scene_loading && role.instance_id == instance_id);
            if eligible && !viewers.contains(&session_id) {
                viewers.push(session_id);
            }
        }
        let leave = actor_aoi_leave_data(vec![actor.uid]);
        for session_id in viewers {
            self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &leave);
        }
    }

    fn actor_buffs_changed(
        &mut self,
        scene: i64,
        instance_id: i64,
        actor: &SceneActorInstance,
        placement: ActorPlacement,
        buffs: &[ActorBuff],
        delta: &ActorBuffDelta,
    ) {
        let added_wire: Vec<BuffInfo> = delta.added.iter().map(ActorBuff::wire).collect();
        match actor.kind {
            ActorKind::Monster => {
                let uid = actor.uid as i64;
                if !self.monsters.contains_key(&uid) {
                    return;
                }
                if let Some(unit) = self.monsters.get_mut(&uid) {
                    unit.buffs = buffs.iter().map(actor_active_buff).collect();
                }
                if !delta.removed_guids.is_empty() {
                    self.publish_monster_buff_removed(uid, &delta.removed_guids);
                }
                if !delta.added.is_empty() {
                    let added: Vec<_> = delta.added.iter().map(actor_active_buff).collect();
                    for buff in &added {
                        self.publish_monster_buff_added(uid, buff);
                    }
                }
                self.refresh_monster_buffs(uid);
            }
            ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
                if !delta.removed_guids.is_empty() {
                    self.broadcast_scene_at_instance(
                        scene,
                        instance_id,
                        placement.pos,
                        0,
                        msg_id::BUFF_REMOVE,
                        &BuffRemoveNotify {
                            unit_id: actor.uid as i64,
                            buff_guids: delta.removed_guids.clone(),
                        },
                    );
                }
                if !added_wire.is_empty() {
                    self.broadcast_scene_at_instance(
                        scene,
                        instance_id,
                        placement.pos,
                        0,
                        msg_id::BUFF_UPDATE,
                        &BuffUpdateNotify {
                            unit_id: actor.uid as i64,
                            buffs: added_wire.clone(),
                            is_view_sync: false,
                        },
                    );
                }
                if !delta.removed_guids.is_empty() || !added_wire.is_empty() {
                    self.broadcast_scene_at_instance(
                        scene,
                        instance_id,
                        placement.pos,
                        0,
                        msg_id::AOI_ATTR_CHANGE,
                        &AoiAttrChange {
                            entity_uuid: actor.uid,
                            buff_info: Some(AoIBuffInfo {
                                add_buffs: added_wire,
                                remove_buffs: delta.removed_guids.clone(),
                            }),
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }
}

impl LoopState {
    pub(crate) fn actor_viewers(
        &self,
        scene: i64,
        instance_id: i64,
        pos: [f32; 3],
        radius: f32,
    ) -> Vec<u64> {
        self.scenes
            .get(&scene)
            .map(|members| {
                members
                    .iter()
                    .copied()
                    .filter(|session_id| {
                        let Some(session) = self.sessions.get(session_id) else {
                            return false;
                        };
                        if session.self_pending {
                            return false;
                        }
                        session.role.as_ref().is_some_and(|role| {
                            !role.scene_loading
                                && role.instance_id == instance_id
                                && aoi::distance2_xz(pos, role.pos) <= radius * radius
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn send_actor_aoi_enter(
        &mut self,
        scene: i64,
        instance_id: i64,
        pos: [f32; 3],
        snapshot: EntityBase,
        track: Option<aoi::Entity>,
    ) {
        let view = actor_aoi_enter_data(vec![snapshot], false);
        for session_id in self.actor_viewers(scene, instance_id, pos, aoi::VIEW_RADIUS) {
            if let Some(entity) = track {
                self.aoi.entry(session_id).or_default().insert(entity);
            }
            self.send_game(session_id, msg_id::SYNC_AOI_VIEW, &view);
        }
    }

    /// Runs one scripted step's actor sync. `actors` is the `SceneActors` field
    /// owned by the scripted instance (`InstanceScript.actors` after wiring).
    pub(crate) fn sync_scripted_actors(
        &mut self,
        scene: i64,
        instance_id: i64,
        actors: &mut SceneActors,
        wanted: &[SceneActor],
    ) -> Option<ActorSync> {
        self.sync_scripted_actors_with_placements(
            scene,
            instance_id,
            actors,
            wanted,
            &HashMap::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_scripted_actors_with_placements(
        &mut self,
        scene: i64,
        instance_id: i64,
        actors: &mut SceneActors,
        wanted: &[SceneActor],
        placements: &HashMap<ActorId, ActorPlacement>,
    ) -> Option<ActorSync> {
        let world_data = self.world_data.clone();
        let resolver = LoopActorResolver {
            world_data: world_data.as_ref(),
            scene,
        };
        let mut serial = self.buff_serial;
        let result = actors.sync_runtime_with_placements(
            wanted,
            placements,
            &resolver,
            self,
            scene,
            instance_id,
            &mut serial,
            crate::now_ms(),
        );
        self.buff_serial = serial;
        result
    }

    /// Destroys all actors of a scripted instance (step settle/leave/close).
    pub(crate) fn destroy_scripted_actors(
        &mut self,
        scene: i64,
        instance_id: i64,
        actors: &mut SceneActors,
    ) -> Vec<SceneActorInstance> {
        let world_data = self.world_data.clone();
        let resolver = LoopActorResolver {
            world_data: world_data.as_ref(),
            scene,
        };
        actors.destroy_runtime(&resolver, self, scene, instance_id)
    }

    /// Completes an authored `{interaction: id}` rule after the normal NPC path
    /// has validated the request. Returns `false` when the current step has no
    /// unambiguous matching interaction rule.
    pub(crate) fn complete_scripted_interaction(
        &mut self,
        instance_id: i64,
        interaction_id: i32,
        carrier_uid: Option<u64>,
    ) -> bool {
        let Some(script) = self.instance_scripts.get(&instance_id) else {
            return false;
        };
        let Some(step) = script.scene.steps.get(script.step) else {
            return false;
        };
        let Some(index) = match_scripted_interaction(step, interaction_id) else {
            return false;
        };
        self.instance_scripts
            .get_mut(&instance_id)
            .unwrap()
            .seen
            .insert(index);
        self.advance_script_instance_with_carrier(instance_id, carrier_uid, false);
        true
    }

    /// Validates and commits one shell-game ring reaction. Planning and buff
    /// application finish before any chat is sent; a stale plan, missing target
    /// or unknown buff therefore leaves both actor state and chat output untouched.
    /// `lib.rs` can call this after a successful scene-actor 32700 response.
    pub(crate) fn commit_scripted_reaction(
        &mut self,
        scene: i64,
        instance_id: i64,
        step: &ScriptedStep,
        req: &NpcInteractionReq,
        actors: &mut SceneActors,
    ) -> Option<ReactionCommit> {
        let world_data = self.world_data.clone();
        let resolver = LoopActorResolver {
            world_data: world_data.as_ref(),
            scene,
        };
        let now = crate::now_ms();
        let plan = plan_shell_game_reaction(
            step,
            req,
            world_data.data().as_ref(),
            now,
            actors,
            &resolver,
        )?;
        let buff = plan.buff.as_ref()?;
        let target = actors.get(buff.uid)?;
        if target.kind == ActorKind::Monster && !self.monsters.contains_key(&(target.uid as i64)) {
            return None;
        }
        let mut serial = self.buff_serial;
        let delta = apply_reaction_buff(
            &plan,
            actors,
            &resolver,
            self,
            scene,
            instance_id,
            &mut serial,
            now,
        )?;
        self.buff_serial = serial;
        self.send_scripted_reaction_chats(scene, instance_id, &plan.chats);
        Some(ReactionCommit::Applied { plan, delta })
    }

    fn send_scripted_reaction_chats(
        &mut self,
        scene: i64,
        instance_id: i64,
        chats: &[SystemBoardCastMsgNtf],
    ) {
        let members: Vec<u64> = self
            .scenes
            .get(&scene)
            .into_iter()
            .flatten()
            .copied()
            .filter(|session_id| {
                self.sessions.get(session_id).is_some_and(|session| {
                    !session.self_pending
                        && session.role.as_ref().is_some_and(|role| {
                            role.instance_id == instance_id && !role.scene_loading
                        })
                })
            })
            .collect();
        for session_id in members {
            for chat in chats {
                self.send_game(session_id, SYSTEM_BOARD_CAST_MSG, chat);
            }
        }
    }

    /// Snapshot for one shown actor: monster actors reuse `monster_entity`
    /// (their unit lives in `LoopState::monsters`), NPC actors reuse the
    /// runtime body and `npc_entity` snapshot shape.
    pub(crate) fn scripted_actor_entity(
        &self,
        scene: i64,
        actors: &SceneActors,
        actor: &SceneActorInstance,
        now: u64,
    ) -> Option<EntityBase> {
        match actor.kind {
            ActorKind::Monster => self
                .monsters
                .get(&(actor.uid as i64))
                .filter(|unit| unit.scene == scene)
                .map(|unit| crate::monster_entity(unit, now)),
            ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
                let profile = actor_entity_profile(self.world_data.data().as_ref(), actor)?;
                actors.entity_snapshot(actor, &profile, now)
            }
        }
    }

    /// AOI candidates contributed by a scripted instance's shown actors. Add
    /// these in `sync_aoi` beside roles/monsters/map NPCs, and use
    /// [`SceneActors::entity_snapshot`] / `scripted_actor_entity` for entered
    /// entities so reconnect/reset resyncs include actors.
    pub(crate) fn scripted_actor_candidates(
        &self,
        scene: i64,
        actors: &SceneActors,
    ) -> Vec<aoi::Candidate> {
        let map = self.world_data.map(scene);
        actors
            .active()
            .iter()
            .filter(|actor| {
                // Monster actors already live in `LoopState::monsters` (and
                // therefore the normal AOI candidate sweep); only NPC actors
                // (or a monster missing from the unit map) need an extra entry.
                matches!(
                    actor.kind,
                    ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop
                ) || !self.monsters.contains_key(&(actor.uid as i64))
            })
            .filter_map(|actor| {
                let placement = actors.placement(actor.uid).or_else(|| {
                    map.points
                        .get(&actor.point())
                        .copied()
                        .and_then(|point| actor_placement(point, actor.offset))
                })?;
                Some(actor_aoi_candidate(actor, placement))
            })
            .collect()
    }
}

impl ScriptedMechanicsWorld for LoopState {
    fn mechanics_preflight(
        &mut self,
        effect: &MechanicsEffect,
        scene: i64,
        actors: &SceneActors,
    ) -> bool {
        match effect {
            MechanicsEffect::SlideStart { player, buff, .. } => {
                self.mechanics_player(*player).is_none()
                    || buff.is_none_or(|buff| self.slide_buff_resolves(buff))
            }
            MechanicsEffect::SlideEnd {
                player, end_skill, ..
            } => {
                self.mechanics_player(*player).is_none()
                    || end_skill.is_none_or(|skill| {
                        self.world_data
                            .data()
                            .row("SkillConfig", i64::from(skill))
                            .is_some()
                    })
            }
            // Cleanup must also work after disconnect; apply simply skips sends.
            MechanicsEffect::SlideCleanup { .. } => true,
            MechanicsEffect::ShuffleWalk { npc, legs, .. } => legs.iter().all(|leg| {
                self.shuffle_actor(scene, actors, *npc, leg.from_point)
                    .is_some()
            }),
            MechanicsEffect::ShuffleSwap {
                bell_npc,
                straight,
                round,
                ..
            } => straight.first().zip(round.first()).is_some_and(|(a, b)| {
                a.from_point != b.from_point
                    && self
                        .shuffle_actor(scene, actors, *bell_npc, a.from_point)
                        .is_some()
                    && self
                        .shuffle_actor(scene, actors, *bell_npc, b.from_point)
                        .is_some()
            }),
            MechanicsEffect::ShuffleActors { wanted, .. } => {
                let resolver = LoopActorResolver {
                    world_data: self.world_data.as_ref(),
                    scene,
                };
                actors.can_sync_runtime(wanted, &resolver)
            }
            MechanicsEffect::ShuffleSay { .. } | MechanicsEffect::SeekSay { .. } => true,
        }
    }

    fn mechanics_apply(&mut self, effect: &MechanicsEffect, scene: i64, actors: &mut SceneActors) {
        match effect {
            MechanicsEffect::SlideStart {
                player,
                custom_datas,
                buff,
            } => {
                let Some(session) = self.mechanics_player(*player) else {
                    return;
                };
                let change = CustomDataChange {
                    entity_id: *player,
                    custom_datas: custom_datas.clone(),
                };
                self.send_game(session, CUSTOM_DATA_CHANGE, &change);
                if let Some(buff) = buff {
                    self.apply_slide_buff(session, *buff);
                }
            }
            MechanicsEffect::SlideEnd {
                player,
                custom_data,
                end_skill,
            } => {
                let Some(session) = self.mechanics_player(*player) else {
                    return;
                };
                self.send_game(
                    session,
                    CUSTOM_DATA_CHANGE,
                    &slide_custom_data_change(*player, custom_data.clone()),
                );
                if let Some(skill) = end_skill {
                    let Some((pos, face)) = self.sessions.get(&session).and_then(|session| {
                        session.role.as_ref().map(|role| (role.pos, role.face))
                    }) else {
                        return;
                    };
                    if let Some(info) = slide_end_skill_info(
                        self.world_data.data().as_ref(),
                        *skill,
                        *player,
                        pos,
                        face,
                        i64::try_from(session).unwrap_or(i64::MAX),
                        crate::now_ms() as i64,
                    ) {
                        self.send_game(session, msg_id::USE_IN_SKILL, &info);
                    }
                }
            }
            MechanicsEffect::SlideCleanup {
                player,
                stop,
                buffs,
            } => {
                let Some(session) = self.mechanics_player(*player) else {
                    return;
                };
                if let Some(stop) = stop {
                    self.send_game(
                        session,
                        CUSTOM_DATA_CHANGE,
                        &slide_custom_data_change(*player, stop.clone()),
                    );
                }
                let guids: Vec<i64> = {
                    let Some(role) = self
                        .sessions
                        .get_mut(&session)
                        .and_then(|session| session.role.as_mut())
                    else {
                        return;
                    };
                    let mut guids = Vec::new();
                    role.buffs.retain(|held| {
                        let remove = buffs.iter().any(|grant| {
                            held.config_id == grant.config_id && held.source_id == grant.source_id
                        });
                        if remove {
                            guids.push(held.guid);
                        }
                        !remove
                    });
                    guids
                };
                if !guids.is_empty() {
                    self.publish_buff_removed(session, &guids);
                    self.refresh_player_control(session);
                }
            }
            MechanicsEffect::ShuffleWalk {
                instance_id,
                npc,
                legs,
            } => {
                for leg in legs {
                    self.send_shuffle_leg(scene, *instance_id, actors, *npc, leg);
                }
            }
            MechanicsEffect::ShuffleSwap {
                instance_id,
                bell_npc,
                straight,
                round,
            } => {
                for leg in straight {
                    self.send_shuffle_leg(scene, *instance_id, actors, *bell_npc, leg);
                }
                for leg in round {
                    self.send_shuffle_leg(scene, *instance_id, actors, *bell_npc, leg);
                }
            }
            MechanicsEffect::ShuffleActors {
                instance_id,
                wanted,
            } => {
                let _ = self.sync_scripted_actors(scene, *instance_id, actors, wanted);
            }
            MechanicsEffect::ShuffleSay {
                instance_id,
                notify,
            } => {
                self.send_seek_or_shuffle_say(scene, *instance_id, notify);
            }
            MechanicsEffect::SeekSay {
                instance_id,
                notify,
            } => {
                self.send_seek_or_shuffle_say(scene, *instance_id, notify);
            }
        }
    }
}

impl LoopState {
    fn send_seek_or_shuffle_say(
        &mut self,
        scene: i64,
        instance_id: i64,
        notify: &SystemBoardCastMsgNtf,
    ) {
        let members: Vec<u64> = self
            .scenes
            .get(&scene)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        for session in members {
            let visible = self.sessions.get(&session).is_some_and(|session| {
                !session.self_pending
                    && session
                        .role
                        .as_ref()
                        .is_some_and(|role| role.instance_id == instance_id && !role.scene_loading)
            });
            if visible {
                self.send_game(session, SYSTEM_BOARD_CAST_MSG, notify);
            }
        }
    }

    fn mechanics_player(&self, player: i64) -> Option<u64> {
        let session_id = *self.role_owner.get(&player)?;
        let session = self.sessions.get(&session_id)?;
        let role = session.role.as_ref()?;
        (role.row.id == player && !session.self_pending && !role.scene_loading)
            .then_some(session_id)
    }

    fn slide_buff_resolves(&self, buff: SlideBuff) -> bool {
        self.world_data
            .data()
            .row("BuffConfig", i64::from(buff.config_id))
            .is_some_and(|row| ro3_data::int(row, "_iBuffID") > 0)
    }

    fn apply_slide_buff(&mut self, session_id: u64, buff: SlideBuff) {
        let data = self.world_data.clone();
        let now = crate::now_ms();
        let mut serial = self.buff_serial;
        let change = {
            let Some(role) = self
                .sessions
                .get_mut(&session_id)
                .and_then(|session| session.role.as_mut())
            else {
                return;
            };
            crate::add_buff(
                &mut role.buffs,
                data.data().as_ref(),
                crate::BuffPlacement {
                    config_id: buff.config_id,
                    duration_ms: buff.duration_ms,
                    source_id: buff.source_id,
                    ..Default::default()
                },
                &mut serial,
                now,
            )
        };
        self.buff_serial = serial;
        if !change.removed.is_empty() {
            self.publish_buff_removed(session_id, &change.removed);
        }
        if let Some(added) = change.added {
            self.publish_buff_added(session_id, &added);
        }
    }

    fn shuffle_actor(
        &self,
        scene: i64,
        actors: &SceneActors,
        npc: i32,
        point: i64,
    ) -> Option<SceneActorInstance> {
        let actor = actors
            .active()
            .iter()
            .find(|actor| actor.npc() == npc && actor.point() == point)?
            .clone();
        match actor.kind {
            ActorKind::Monster if !self.monsters.contains_key(&(actor.uid as i64)) => None,
            ActorKind::Npc | ActorKind::Trigger | ActorKind::Prop => {
                let resolver = LoopActorResolver {
                    world_data: self.world_data.as_ref(),
                    scene,
                };
                resolver.placement(point, actor.offset).map(|_| actor)
            }
            _ => Some(actor),
        }
    }

    fn send_shuffle_leg(
        &mut self,
        scene: i64,
        instance_id: i64,
        actors: &mut SceneActors,
        npc: i32,
        leg: &ShuffleLeg,
    ) {
        let Some(actor) = self.shuffle_actor(scene, actors, npc, leg.from_point) else {
            return;
        };
        let notify = leg.movement_notify(actor.uid as i64, crate::now_ms() as i64);
        let viewers = self.actor_viewers(
            scene,
            instance_id,
            map_point_pos(leg.from),
            aoi::VIEW_RADIUS,
        );
        for session in viewers {
            self.send_game(session, msg_id::MOVEMENT_CHANGE, &notify);
        }
        let placement = ActorPlacement {
            pos: map_point_pos(leg.to),
            face: leg.face,
        };
        actors.set_placement(actor.uid, placement);
        if actor.kind == ActorKind::Monster {
            if let Some(unit) = self.monsters.get_mut(&(actor.uid as i64)) {
                unit.pos = placement.pos;
                unit.face = placement.face;
            }
        }
    }
}

fn map_point_pos(point: MapPoint) -> [f32; 3] {
    [point.x, point.y, point.z]
}

/// `enum_CustomData.Player_SlideState`: 1 enters the slide, 0 leaves it.
pub const SLIDE_STATE_DATA: i64 = 5_400_001;
/// `enum_CustomData.Player_SlideSpeed`: `[side, down]` in cm/s.
pub const SLIDE_SPEED_DATA: i64 = 5_400_003;
/// `enum_CustomData.Player_SlideCameraId`: the client Camera row to switch to.
pub const SLIDE_CAMERA_DATA: i64 = 5_400_005;
/// Upstream `SlideBuffMs`: the slide's buff lasts longer than any slide and is
/// cleared by the scene change or death instead of expiring first.
pub const SLIDE_BUFF_MS: i64 = 120_000;
/// Upstream `SlideLegSamples`: the most points a sliding walk leg is sampled at.
pub const SLIDE_LEG_SAMPLES: usize = 100;

fn slide_speed_custom_data(slide: &Slide) -> CustomData {
    CustomData {
        id: SLIDE_SPEED_DATA,
        custom_param: Some(CustomParam {
            tp: custom_param::ParamType::ListLong as i32,
            list_long_param: vec![i64::from(slide.side_cm), i64::from(slide.down_cm)],
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Builds one `Player_SlideSpeed`/`Player_SlideCameraId`/`Player_SlideState`
/// 31018 payload value. `camera` is emitted only when non-zero.
pub fn slide_custom_data(slide: &Slide) -> Vec<CustomData> {
    let mut data = vec![slide_speed_custom_data(slide)];
    if slide.camera != 0 {
        data.push(CustomData {
            id: SLIDE_CAMERA_DATA,
            custom_param: Some(CustomParam {
                tp: custom_param::ParamType::Long as i32,
                long_param: i64::from(slide.camera),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    data.push(slide_state_custom_data(1));
    data
}

/// The 31018 payload for a slide state (1 enters, 0 leaves).
pub fn slide_state_custom_data(state: i64) -> CustomData {
    CustomData {
        id: SLIDE_STATE_DATA,
        custom_param: Some(CustomParam {
            tp: custom_param::ParamType::Long as i32,
            long_param: state,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Wraps one custom data value in the 31018 change sent to its entity/viewers.
pub fn slide_custom_data_change(entity_id: i64, data: CustomData) -> CustomDataChange {
    CustomDataChange {
        entity_id,
        custom_datas: vec![data],
    }
}

/// One player's stored slide state (upstream `WorldState.CustomData` entries).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SlideRuntime {
    pub state: Option<i64>,
    pub speed: Option<[i32; 2]>,
    pub camera: Option<i32>,
}

/// The buff a slide grants at its start (`SlideBuffMs`, source = role id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideBuff {
    pub config_id: i32,
    pub duration_ms: i64,
    pub source_id: i64,
}

/// What starting a slide sends: speed first, optional camera, then state 1,
/// followed by the optional buff placement.
#[derive(Debug, Clone, PartialEq)]
pub struct SlideStartEffect {
    pub custom_datas: Vec<CustomData>,
    pub buff: Option<SlideBuff>,
}

/// What completing a slide sends for a still-sliding player: state 0 and the
/// optional end animation skill id.
#[derive(Debug, Clone, PartialEq)]
pub struct SlideEndEffect {
    pub custom_data: CustomData,
    pub end_skill: Option<i32>,
}

impl SlideRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Upstream `Sliding`: state 1 means the player is on a slide.
    pub fn is_sliding(&self) -> bool {
        self.state == Some(1)
    }

    /// Upstream `StartSlideAsync`. Validation happens before any state
    /// mutation, so an unresolved skill/buff leaves the runtime untouched and
    /// emits no commands. Repeated starts re-emit the same ordered commands;
    /// a camera of 0 leaves an existing stored camera alone, as upstream does.
    pub fn start(
        &mut self,
        slide: &Slide,
        resolver: &impl ActorResolver,
        source_id: i64,
    ) -> Option<SlideStartEffect> {
        if !validate_slide(slide, resolver) {
            return None;
        }
        let custom_datas = slide_custom_data(slide);
        let buff = (slide.buff != 0).then_some(SlideBuff {
            config_id: slide.buff,
            duration_ms: SLIDE_BUFF_MS,
            source_id,
        });
        self.speed = Some([slide.side_cm, slide.down_cm]);
        if slide.camera != 0 {
            self.camera = Some(slide.camera);
        }
        self.state = Some(1);
        Some(SlideStartEffect { custom_datas, buff })
    }

    /// Upstream `StopSlideAsync` without the end animation (leave/death/scene
    /// change): only a sliding state emits state 0, then all stored values are
    /// dropped. A repeated stop is a no-op.
    pub fn stop(&mut self) -> Option<CustomData> {
        if !self.is_sliding() {
            return None;
        }
        self.state = None;
        self.speed = None;
        self.camera = None;
        Some(slide_state_custom_data(0))
    }

    /// Upstream `EndSlideAsync`: stops the slide and returns the optional end
    /// animation. A player that is not sliding emits neither.
    pub fn end(&mut self, slide: &Slide) -> Option<SlideEndEffect> {
        let custom_data = self.stop()?;
        Some(SlideEndEffect {
            custom_data,
            end_skill: (slide.end_skill != 0).then_some(slide.end_skill),
        })
    }
}

/// Builds the 31100 skill timeline for a slide's end animation (`PlayAct`,
/// no hit), or `None` when `skill_id` is 0 or its SkillConfig row is absent.
pub fn slide_end_skill_info(
    data: &GameData,
    skill_id: i32,
    entity_id: i64,
    pos: [f32; 3],
    face: f32,
    session_id: i64,
    now_ms: i64,
) -> Option<UseInSkillInfo> {
    if skill_id == 0 {
        return None;
    }
    let row = data.row("SkillConfig", i64::from(skill_id))?;
    Some(UseInSkillInfo {
        src_id: entity_id,
        skill_id,
        target_id: entity_id,
        target_pos: Some(Vec3 {
            x: pos[0],
            y: pos[1],
            z: pos[2],
        }),
        face,
        session_id,
        chant_ms: 0,
        skill_ms: ro3_data::int(row, "_iActionTime") as i32,
        play_act: true,
        start_time: now_ms,
        ..Default::default()
    })
}

/// Upstream `Reached`: whether a sliding walk leg crossed a region. The final
/// position is tested first; only a sliding (or explicitly `test_leg`) leg is
/// sampled between reports, at most [`SLIDE_LEG_SAMPLES`] points.
pub fn slide_leg_reached(
    from: [f32; 2],
    to: [f32; 2],
    sliding: bool,
    test_leg: bool,
    mut inside: impl FnMut(f32, f32) -> bool,
) -> bool {
    if inside(to[0], to[1]) {
        return true;
    }
    if !test_leg && !sliding {
        return false;
    }
    let dx = to[0] - from[0];
    let dz = to[1] - from[1];
    let distance = (dx * dx + dz * dz).sqrt();
    if !distance.is_finite() {
        return false;
    }
    let steps = (distance.ceil() as usize).min(SLIDE_LEG_SAMPLES);
    for index in 1..steps {
        let fraction = index as f32 / steps as f32;
        if inside(from[0] + dx * fraction, from[1] + dz * fraction) {
            return true;
        }
    }
    false
}

/// Upstream `ShufflePauseMs`: pause after Katie hides and between swaps.
pub const SHUFFLE_PAUSE_MS: i64 = 300;
/// Upstream `CatLeadMs`: Katie stands at her place first.
pub const SHUFFLE_CAT_LEAD_MS: i64 = 3_000;
/// Upstream `CmPerSecond` fallback when the cat has no MonsterTemplate speed.
pub const SHUFFLE_DEFAULT_SPEED_CM: i32 = 300;

/// Upstream `MonsterService.Distance` on the X/Z plane, metres.
pub fn shuffle_distance(from: MapPoint, to: MapPoint) -> f32 {
    let dx = from.x - to.x;
    let dz = from.z - to.z;
    (dx * dx + dz * dz).sqrt()
}

/// Upstream `LegMs`: `ceil(distance / max(0.01, speedCm / 100) * 1000)`.
pub fn shuffle_leg_ms(from: MapPoint, to: MapPoint, speed_cm: i32) -> i64 {
    let speed = (speed_cm as f32 / 100.0).max(0.01);
    (shuffle_distance(from, to) / speed * 1000.0).ceil() as i64
}

/// Upstream `PathMs`: the sum of a path's consecutive leg times.
pub fn shuffle_path_ms(path: &[MapPoint], speed_cm: i32) -> i64 {
    path.windows(2).fold(0i64, |total, leg| {
        total.saturating_add(shuffle_leg_ms(leg[0], leg[1], speed_cm))
    })
}

/// Upstream `SwapPaths` as point ids: the first Bell crosses straight from
/// `from` to `to`; the second goes round by the mark in front of `to` and the
/// mark in front of `from`.
pub fn shuffle_swap_paths(shuffle: &Shuffle, from: i64, to: i64) -> Option<(Vec<i64>, Vec<i64>)> {
    let lane_to = *shuffle.lanes.get(&to)?;
    let lane_from = *shuffle.lanes.get(&from)?;
    Some((vec![from, to], vec![to, lane_to, lane_from, from]))
}

/// Upstream `SwapMs`: the longer of the straight and round walks.
pub fn shuffle_swap_ms(
    shuffle: &Shuffle,
    from: i64,
    to: i64,
    points: &HashMap<i64, MapPoint>,
) -> Option<i64> {
    let (straight, round) = shuffle_swap_paths(shuffle, from, to)?;
    let straight: Vec<MapPoint> = straight
        .into_iter()
        .map(|point| points.get(&point).copied())
        .collect::<Option<_>>()?;
    let round: Vec<MapPoint> = round
        .into_iter()
        .map(|point| points.get(&point).copied())
        .collect::<Option<_>>()?;
    Some(
        shuffle_path_ms(&straight, shuffle.speed_cm).max(shuffle_path_ms(&round, shuffle.speed_cm)),
    )
}

/// One walking leg a shuffle actor sends as 31081.
#[derive(Debug, Clone, PartialEq)]
pub struct ShuffleLeg {
    pub from_point: i64,
    pub to_point: i64,
    pub from: MapPoint,
    pub to: MapPoint,
    pub face: f32,
    pub speed_cm: i32,
    pub duration_ms: i64,
}

/// Builds one `WalkLegAsync` leg; non-finite points fail closed.
pub fn shuffle_walk_leg(
    from_point: i64,
    from: MapPoint,
    to_point: i64,
    to: MapPoint,
    speed_cm: i32,
) -> Option<ShuffleLeg> {
    if ![from.x, from.y, from.z, from.face, to.x, to.y, to.z, to.face]
        .iter()
        .all(|value| value.is_finite())
    {
        return None;
    }
    Some(ShuffleLeg {
        from_point,
        to_point,
        from,
        to,
        face: crate::facing_angle(from.x, from.z, to.x, to.z),
        speed_cm,
        duration_ms: shuffle_leg_ms(from, to, speed_cm),
    })
}

impl ShuffleLeg {
    /// Upstream `WalkLegAsync`'s 31081 `MovementChangeNtf`. The actor's server
    /// position moves to the leg's end at send time while the packet animates
    /// from `from`; walk speed is `speedCm / 100` m/s.
    pub fn movement_notify(&self, uid: i64, server_time_ms: i64) -> MovementChangeNtf {
        MovementChangeNtf {
            uid,
            trans_type: MovementTransitionType::MoveTransNormal as i32,
            movement_info: Some(MovementInfo {
                pos: Some(Vec3 {
                    x: self.from.x,
                    y: self.from.y,
                    z: self.from.z,
                }),
                server_time: server_time_ms,
                move_duration: i32::try_from(self.duration_ms.max(1)).unwrap_or(i32::MAX),
                face: self.face,
                move_type: MovementType::MoveTypeWalk as i32,
                movement_walk: Some(MovementWalk {
                    dir: self.face,
                    speed: self.speed_cm as f32 / 100.0,
                    acc: 0.0,
                    end_height: self.to.y,
                }),
                ..Default::default()
            }),
        }
    }
}

/// Katie's walk under her Bell.
#[derive(Debug, Clone, PartialEq)]
pub struct ShuffleCatPlan {
    pub npc: i32,
    pub from: i64,
    pub hidden: i64,
    pub speed_cm: i32,
    pub lead_ms: i64,
    pub walk_start_ms: i64,
    pub end_ms: i64,
    pub legs: Vec<ShuffleLeg>,
}

/// One pair of Bells trading places.
#[derive(Debug, Clone, PartialEq)]
pub struct ShuffleSwapPlan {
    pub from: i64,
    pub to: i64,
    pub start_ms: i64,
    pub duration_ms: i64,
    pub straight: Vec<ShuffleLeg>,
    pub round: Vec<ShuffleLeg>,
}

/// The deterministic timeline of `StartShuffleAsync`: Katie's walk (when any),
/// each swap's start/duration/paths and the moment the rings appear and the
/// line goes out. All times are milliseconds from step start.
#[derive(Debug, Clone, PartialEq)]
pub struct ShuffleSchedule {
    pub cat: Option<ShuffleCatPlan>,
    pub swaps: Vec<ShuffleSwapPlan>,
    pub rings_at_ms: i64,
    pub say_at_ms: i64,
    pub say: i32,
    pub after: Vec<i32>,
    pub ring: i32,
    pub ends: i64,
}

fn shuffle_legs(
    path: &[i64],
    resolver: &impl ActorResolver,
    speed_cm: i32,
) -> Option<Vec<ShuffleLeg>> {
    if path.len() < 2 {
        return None;
    }
    let mut legs = Vec::with_capacity(path.len() - 1);
    for pair in path.windows(2) {
        let from = resolver.scene_point(pair[0])?;
        let to = resolver.scene_point(pair[1])?;
        legs.push(shuffle_walk_leg(pair[0], from, pair[1], to, speed_cm)?);
    }
    Some(legs)
}

impl Shuffle {
    /// Validates and resolves the shuffle into its pure timeline. Any unknown
    /// reference or missing point returns `None`; nothing partial is emitted.
    pub fn schedule(
        &self,
        actors: &[SceneActor],
        resolver: &impl ActorResolver,
    ) -> Option<ShuffleSchedule> {
        if !validate_shuffle(actors, self, resolver) {
            return None;
        }
        let mut at = 0i64;
        let cat = if self.cat_npc != 0 {
            let from = resolver.scene_point(self.cat_from)?;
            let hidden = resolver.scene_point(self.hidden)?;
            let speed_cm = resolver
                .npc_speed_cm(self.cat_npc)
                .filter(|speed| *speed > 0)
                .unwrap_or(SHUFFLE_DEFAULT_SPEED_CM);
            let leg = shuffle_walk_leg(self.cat_from, from, self.hidden, hidden, speed_cm)?;
            let end_ms = SHUFFLE_CAT_LEAD_MS.checked_add(leg.duration_ms)?;
            at = end_ms.checked_add(SHUFFLE_PAUSE_MS)?;
            Some(ShuffleCatPlan {
                npc: self.cat_npc,
                from: self.cat_from,
                hidden: self.hidden,
                speed_cm,
                lead_ms: SHUFFLE_CAT_LEAD_MS,
                walk_start_ms: SHUFFLE_CAT_LEAD_MS,
                end_ms,
                legs: vec![leg],
            })
        } else {
            None
        };
        let mut swaps = Vec::with_capacity(self.swaps.len());
        for &(from, to) in &self.swaps {
            let (straight_path, round_path) = shuffle_swap_paths(self, from, to)?;
            let straight = shuffle_legs(&straight_path, resolver, self.speed_cm)?;
            let round = shuffle_legs(&round_path, resolver, self.speed_cm)?;
            let straight_ms = straight
                .iter()
                .try_fold(0i64, |total, leg| total.checked_add(leg.duration_ms))?;
            let round_ms = round
                .iter()
                .try_fold(0i64, |total, leg| total.checked_add(leg.duration_ms))?;
            let duration_ms = straight_ms.max(round_ms);
            let start_ms = at;
            at = at.checked_add(duration_ms)?.checked_add(SHUFFLE_PAUSE_MS)?;
            swaps.push(ShuffleSwapPlan {
                from,
                to,
                start_ms,
                duration_ms,
                straight,
                round,
            });
        }
        Some(ShuffleSchedule {
            cat,
            swaps,
            rings_at_ms: at,
            say_at_ms: at,
            say: self.say,
            after: self.after.clone(),
            ring: self.ring,
            ends: self.ends(),
        })
    }
}

/// One swap applied to a pure Bell board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShuffleSwapTransition {
    pub from: i64,
    pub to: i64,
    pub from_slot: usize,
    pub to_slot: usize,
    pub hidden_point: i64,
}

/// The shell game's Bell positions without any world side effects. Bells keep
/// their slot (actor identity) while `point` values swap, so the slot holding
/// Katie's Bell tracked through the swaps ends at [`Shuffle::ends`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShuffleBoard {
    pub bells: Vec<i64>,
    pub hidden_slot: usize,
    pub rings_shown: bool,
}

impl ShuffleBoard {
    /// Builds the board from the step's Bell actors. Missing/duplicate hidden
    /// points or duplicate Bell points fail closed.
    pub fn start(actors: &[SceneActor], shuffle: &Shuffle) -> Option<Self> {
        let bells: Vec<i64> = actors
            .iter()
            .filter(|actor| actor.npc == shuffle.bell)
            .map(|actor| actor.point)
            .collect();
        if bells.is_empty() {
            return None;
        }
        let unique: HashSet<i64> = bells.iter().copied().collect();
        if unique.len() != bells.len() {
            return None;
        }
        let hidden_slot = bells.iter().position(|point| *point == shuffle.hidden)?;
        Some(Self {
            bells,
            hidden_slot,
            rings_shown: false,
        })
    }

    /// Where Katie's Bell currently stands.
    pub fn hidden_point(&self) -> i64 {
        self.bells[self.hidden_slot]
    }

    /// Swaps the Bells at two points atomically; missing/identical points leave
    /// the board unchanged. Swapping the same pair twice naturally reverses it.
    pub fn apply_swap(&mut self, from: i64, to: i64) -> Option<ShuffleSwapTransition> {
        if from == to {
            return None;
        }
        let from_slot = self.bells.iter().position(|point| *point == from)?;
        let to_slot = self.bells.iter().position(|point| *point == to)?;
        if from_slot == to_slot {
            return None;
        }
        self.bells.swap(from_slot, to_slot);
        Some(ShuffleSwapTransition {
            from,
            to,
            from_slot,
            to_slot,
            hidden_point: self.hidden_point(),
        })
    }

    /// Applies every swap in order atomically: a failure at any swap rolls the
    /// whole board back.
    pub fn apply_swaps(&mut self, shuffle: &Shuffle) -> Option<Vec<ShuffleSwapTransition>> {
        if shuffle.swaps.is_empty() {
            return None;
        }
        let mut next = self.clone();
        let mut transitions = Vec::with_capacity(shuffle.swaps.len());
        for &(from, to) in &shuffle.swaps {
            transitions.push(next.apply_swap(from, to)?);
        }
        *self = next;
        Some(transitions)
    }

    /// The rings come only after the swaps; repeating the trigger returns
    /// `false` and changes nothing.
    pub fn show_rings(&mut self) -> bool {
        if self.rings_shown {
            return false;
        }
        self.rings_shown = true;
        true
    }
}

/// The actors a shuffle step shows: the rings in `shuffle.after` are held back
/// until the swaps stop; other actors stay.
pub fn shuffle_step_actors(
    actors: &[SceneActor],
    shuffle: &Shuffle,
    rings_shown: bool,
) -> Vec<SceneActor> {
    if rings_shown {
        return actors.to_vec();
    }
    actors
        .iter()
        .filter(|actor| !shuffle.after.contains(&actor.npc))
        .cloned()
        .collect()
}

/// Resolves the Bell under a chosen ring's scene point after the authored
/// swaps. Actor ids keep their original `(npc, point)` while placements move, so
/// looking up `point` directly on live actors is wrong once a Bell has crossed
/// to another point. The board maps the final point back to the original actor
/// slot; missing or duplicate candidates fail closed.
pub fn shuffle_bell_uid_at_point(
    actors: &[SceneActor],
    live: &SceneActors,
    shuffle: &Shuffle,
    ring_point: i64,
) -> Option<u64> {
    let original_points: Vec<i64> = actors
        .iter()
        .filter(|actor| actor.npc == shuffle.bell)
        .map(|actor| actor.point)
        .collect();
    let mut board = ShuffleBoard::start(actors, shuffle)?;
    if original_points.len() != board.bells.len() {
        return None;
    }
    board.apply_swaps(shuffle)?;
    if board.hidden_point() != shuffle.ends() {
        return None;
    }
    let final_slot = board.bells.iter().position(|point| *point == ring_point)?;
    let original_point = *original_points.get(final_slot)?;
    let mut bells = live
        .active()
        .iter()
        .filter(|actor| actor.npc() == shuffle.bell && actor.point() == original_point);
    let bell = bells.next()?;
    bells.next().is_none().then_some(bell.uid)
}

/// Upstream `Raids.SayAsync`: 1022 with `MsgSource.Npc`, the ChatConfig line
/// and the speaking actor's uid (0 when the step has no matching speaker).
pub fn shuffle_say_notify(chat_id: i32, speaker_uid: i64) -> SystemBoardCastMsgNtf {
    SystemBoardCastMsgNtf {
        source: MsgSource::Npc as i32,
        chat_id,
        player_id: speaker_uid,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionEvent {
    Start,
    Ignored,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionBuff {
    pub uid: u64,
    pub actor: ActorId,
    pub config_id: i32,
}

/// A fully resolved reaction batch. Planning is pure; callers send `chats` and
/// commit `buff` through [`apply_reaction_buff`] only after their own preflight.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReactionPlan {
    pub chats: Vec<SystemBoardCastMsgNtf>,
    pub buff: Option<ReactionBuff>,
}

/// Result of the LoopState-facing reaction commit. Repeated reactions are
/// replayed as buff remove/add events and still return their chat plan.
#[derive(Debug, Clone, PartialEq)]
pub enum ReactionCommit {
    Applied {
        plan: ReactionPlan,
        delta: ActorBuffDelta,
    },
}

/// Resolves a reaction against live actor UIDs. `target_uid` is mandatory for
/// ignored/complete outcomes and must be the Bell selected by the chosen ring;
/// duplicate Bell NPC ids are therefore never guessed.
#[allow(clippy::too_many_arguments)]
pub fn plan_reaction(
    actors: &[SceneActor],
    mechanics: &StepMechanics,
    event: ReactionEvent,
    speaker_uid: u64,
    target_uid: Option<u64>,
    live: &SceneActors,
    resolver: &impl ActorResolver,
) -> Option<ReactionPlan> {
    let reaction = mechanics.reaction.as_ref()?;
    if !validate_reaction(actors, mechanics, resolver) {
        return None;
    }
    let speaker = live.get(speaker_uid)?;
    if speaker.npc() != reaction.speaker {
        return None;
    }
    let speaker_uid = i64::try_from(speaker_uid).ok()?;
    let mut plan = ReactionPlan::default();
    match event {
        ReactionEvent::Start => {
            plan.chats = reaction
                .start
                .iter()
                .map(|chat| shuffle_say_notify(*chat, speaker_uid))
                .collect();
        }
        ReactionEvent::Ignored | ReactionEvent::Complete => {
            let effect = match event {
                ReactionEvent::Ignored => &reaction.ignored,
                ReactionEvent::Complete => &reaction.complete,
                ReactionEvent::Start => unreachable!(),
            };
            let uid = target_uid?;
            let target = live.get(uid)?;
            if target.npc() != effect.on {
                return None;
            }
            plan.chats.push(shuffle_say_notify(effect.say, speaker_uid));
            plan.buff = Some(ReactionBuff {
                uid,
                actor: target.id,
                config_id: effect.buff,
            });
        }
    }
    Some(plan)
}

/// Maps one validated shell-game ring interaction to its reaction batch.
///
/// Evidence used here is deliberately narrow: the selected live ring must be
/// one of `shuffle.after`, its NPC interaction must carry exactly one action
/// 210 message, that message must match the step's complete/ignore rule, and
/// the Bell target is the actor slot that the authored swaps place under the
/// ring. Message 12 alone is ambiguous because two rings send it; the request's
/// live ring UID is therefore mandatory. A complete message on a non-Katie ring
/// (or an ignored message on Katie's ring) fails closed.
#[allow(clippy::too_many_arguments)]
pub fn plan_shell_game_reaction(
    step: &ScriptedStep,
    req: &NpcInteractionReq,
    data: &GameData,
    now: u64,
    live: &SceneActors,
    resolver: &impl ActorResolver,
) -> Option<ReactionPlan> {
    let shuffle = step.mechanics.shuffle.as_ref()?;
    if !validate_shuffle(&step.actors, shuffle, resolver) {
        return None;
    }
    let handled = live.handle_interaction(req, data, now)?;
    if handled.response.result != 0 {
        return None;
    }
    let ring = handled.active?;
    if !shuffle.after.contains(&ring.npc()) {
        return None;
    }
    let message = handled.message?;
    let event = match match_scripted_trigger(step, TriggerKind::Message, message)? {
        ScriptedTriggerMatch::Complete(_) => ReactionEvent::Complete,
        ScriptedTriggerMatch::Ignore => ReactionEvent::Ignored,
    };
    match event {
        ReactionEvent::Complete if ring.npc() != shuffle.ring || ring.point() != shuffle.ends() => {
            return None;
        }
        ReactionEvent::Ignored if ring.npc() == shuffle.ring => return None,
        _ => {}
    }
    let bell_uid = shuffle_bell_uid_at_point(&step.actors, live, shuffle, ring.point())?;
    let reaction = step.mechanics.reaction.as_ref()?;
    let mut speakers = live
        .active()
        .iter()
        .filter(|actor| actor.npc() == reaction.speaker);
    let speaker = speakers.next()?;
    if speakers.next().is_some() {
        return None;
    }
    plan_reaction(
        &step.actors,
        &step.mechanics,
        event,
        speaker.uid,
        Some(bell_uid),
        live,
        resolver,
    )
}

/// Commits the buff half of a reaction plan atomically. The chat half remains
/// caller-owned so a transport failure policy cannot accidentally duplicate a
/// line while retrying the actor update.
#[allow(clippy::too_many_arguments)]
pub fn apply_reaction_buff(
    plan: &ReactionPlan,
    live: &mut SceneActors,
    resolver: &impl ActorResolver,
    world: &mut impl SceneActorWorld,
    scene: i64,
    instance_id: i64,
    buff_serial: &mut i64,
    now: u64,
) -> Option<ActorBuffDelta> {
    let buff = plan.buff.as_ref()?;
    if live.get(buff.uid)?.id != buff.actor {
        return None;
    }
    live.replay_runtime_buff(
        buff.uid,
        buff.config_id,
        resolver,
        world,
        scene,
        instance_id,
        buff_serial,
        now,
    )
}

/// Wire ids local to this slice; `lib.rs` does not need new constants to call it.
pub const CUSTOM_DATA_CHANGE: u32 = 31018;
pub const SYSTEM_BOARD_CAST_MSG: u32 = 1022;
pub const SEEK_OPENING_GAP_MS: u64 = 1_500;
pub const SEEK_WARN_MS: u64 = 3_000;
pub const SEEK_PAUSE_MS: u64 = 3_000;
pub const SEEK_FALLBACK_COUNTDOWN_MS: u64 = 5_000;

/// One loaded participant at lookup time. The caller filters loading and
/// non-instance members; dead/reconnect-pending participants still count, matching
/// upstream `Present(a).Where(Loaded && !SceneLoading)`. Positions are horizontal X/Z metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeekParticipant {
    pub role: i64,
    pub pos: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekPhase {
    Opening { next: usize },
    Round { round: i32 },
    Countdown { lookup_at_ms: u64 },
    Look { round: i32 },
}

/// The only current delayed callback for a game. Replacing the runtime also
/// replaces its generation, so no callback from an older game can survive.
#[derive(Debug, Clone)]
pub struct SeekRuntime {
    pub instance_id: i64,
    pub scene: i64,
    pub generation: u64,
    seek: Seek,
    hiding_points: Vec<(i64, f32)>,
    phase: SeekPhase,
    pub due_at_ms: u64,
    pub round: i32,
    pub searched: HashSet<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeekLook {
    /// No loaded participants: upstream does nothing and leaves no timer.
    Empty,
    Found,
    /// Chats precede committing the completion through the normal step path.
    Won {
        completion_index: usize,
        point: i64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeekEvent {
    Say(SystemBoardCastMsgNtf),
    Look(SeekLook),
    /// A present but malformed countdown row fails closed instead of falling
    /// back to an invented duration.
    InvalidCountdown,
}

/// Upstream `SeekChatAsync`: 1022 System, source Npc, scene actor uid as the
/// bubble target. A missing actor uses uid zero, not a fabricated world unit.
pub fn seek_chat(chat: i32, actor_uid: u64) -> SystemBoardCastMsgNtf {
    SystemBoardCastMsgNtf {
        source: MsgSource::Npc as i32,
        chat_id: chat,
        player_id: i64::try_from(actor_uid).unwrap_or(i64::MAX),
        ..Default::default()
    }
}

impl MechanicsRuntime {
    pub fn start_seek(
        &mut self,
        instance_id: i64,
        scene: i64,
        generation: u64,
        seek: &Seek,
        hiding_points: &[Trigger],
        now_ms: u64,
    ) {
        self.seeks.insert(
            instance_id,
            SeekRuntime {
                instance_id,
                scene,
                generation,
                seek: seek.clone(),
                hiding_points: hiding_points
                    .iter()
                    .map(|trigger| (trigger.id, trigger.radius))
                    .collect(),
                phase: if seek.opening.is_empty() {
                    SeekPhase::Round { round: 1 }
                } else {
                    SeekPhase::Opening { next: 0 }
                },
                due_at_ms: now_ms,
                round: 1,
                searched: HashSet::new(),
            },
        );
    }

    pub fn due_seeks(&self, now_ms: u64) -> Vec<i64> {
        let mut due = self
            .seeks
            .iter()
            .filter(|(_, runtime)| now_ms >= runtime.due_at_ms)
            .map(|(instance_id, _)| *instance_id)
            .collect::<Vec<_>>();
        due.sort_unstable();
        due
    }

    /// Takes one callback exactly once. The caller validates that its instance,
    /// step and generation are still current before calling. Late ticks process
    /// one phase; round/look pauses start from the actual callback, as upstream.
    pub fn take_due_seek(
        &mut self,
        instance_id: i64,
        generation: u64,
        now_ms: u64,
        live_actor_uid: u64,
        members: &[SeekParticipant],
        resolver: &impl ActorResolver,
    ) -> Option<Vec<SeekEvent>> {
        let runtime = self.seeks.get(&instance_id)?;
        if runtime.generation != generation || now_ms < runtime.due_at_ms {
            return None;
        }
        let round = runtime.round;
        let mut next = runtime.clone();
        let mut events = Vec::new();
        match next.phase {
            SeekPhase::Opening {
                next: opening_index,
            } => {
                if let Some(chat) = next.seek.opening.get(opening_index) {
                    events.push(SeekEvent::Say(seek_chat(*chat, live_actor_uid)));
                    next.phase = if opening_index + 1 == next.seek.opening.len() {
                        SeekPhase::Round { round: 1 }
                    } else {
                        SeekPhase::Opening {
                            next: opening_index + 1,
                        }
                    };
                    next.due_at_ms = runtime.due_at_ms.saturating_add(SEEK_OPENING_GAP_MS);
                } else {
                    next.phase = SeekPhase::Round { round: 1 };
                    next.due_at_ms = runtime.due_at_ms.saturating_add(SEEK_OPENING_GAP_MS);
                }
            }
            SeekPhase::Round { round } => {
                events.push(SeekEvent::Say(seek_chat(next.seek.round, live_actor_uid)));
                let countdown = match resolver.chat_time_ms(next.seek.countdown) {
                    Some(ms) => ms,
                    None if resolver.has_chat(next.seek.countdown) => {
                        self.seeks.remove(&instance_id);
                        events.push(SeekEvent::InvalidCountdown);
                        return Some(events);
                    }
                    None => SEEK_FALLBACK_COUNTDOWN_MS,
                };
                let warn_at = now_ms.saturating_add(SEEK_WARN_MS);
                next.phase = SeekPhase::Countdown {
                    lookup_at_ms: warn_at.saturating_add(countdown),
                };
                next.due_at_ms = warn_at;
                next.round = round;
            }
            SeekPhase::Countdown { lookup_at_ms } => {
                events.push(SeekEvent::Say(seek_chat(
                    next.seek.countdown,
                    live_actor_uid,
                )));
                next.phase = SeekPhase::Look { round };
                next.due_at_ms = lookup_at_ms;
            }
            SeekPhase::Look { round } => {
                if members.is_empty() {
                    self.seeks.remove(&instance_id);
                    return Some(vec![SeekEvent::Look(SeekLook::Empty)]);
                }
                let mut places = Vec::new();
                for member in members {
                    let place = next.hiding_place(member, resolver);
                    if place.is_none() {
                        events.push(SeekEvent::Say(seek_chat(next.seek.found, live_actor_uid)));
                        next.round = 1;
                        next.searched.clear();
                        next.phase = SeekPhase::Round { round: 1 };
                        next.due_at_ms = now_ms.saturating_add(SEEK_PAUSE_MS);
                        events.push(SeekEvent::Look(SeekLook::Found));
                        self.seeks.insert(instance_id, next);
                        return Some(events);
                    }
                    places.push(place.expect("checked above"));
                }
                for place in &places {
                    if let Some(at) = resolver.scene_point(*place) {
                        for (trigger, _) in &next.hiding_points {
                            if resolver.scene_point(*trigger).is_some_and(|point| {
                                horizontal_distance(at.x, at.z, point.x, point.z)
                                    <= next.seek.searched_radius
                            }) {
                                next.searched.insert(*trigger);
                            }
                        }
                    }
                }
                if round >= next.seek.rounds {
                    let first = places[0];
                    events.push(SeekEvent::Say(seek_chat(next.seek.won, live_actor_uid)));
                    events.push(SeekEvent::Look(SeekLook::Won {
                        completion_index: next
                            .hiding_points
                            .iter()
                            .position(|(point, _)| *point == first)
                            .unwrap_or(0),
                        point: first,
                    }));
                    self.seeks.remove(&instance_id);
                    return Some(events);
                }
                events.push(SeekEvent::Say(seek_chat(next.seek.longer, live_actor_uid)));
                next.round = round + 1;
                next.phase = SeekPhase::Round { round: next.round };
                next.due_at_ms = now_ms.saturating_add(SEEK_PAUSE_MS);
            }
        }
        self.seeks.insert(instance_id, next);
        Some(events)
    }
}

fn horizontal_distance(ax: f32, az: f32, bx: f32, bz: f32) -> f32 {
    ((ax - bx) * (ax - bx) + (az - bz) * (az - bz)).sqrt()
}

impl SeekRuntime {
    fn hiding_place(&self, member: &SeekParticipant, resolver: &impl ActorResolver) -> Option<i64> {
        self.hiding_points
            .iter()
            .find(|(point, radius)| {
                !self.searched.contains(point)
                    && resolver.scene_point(*point).is_some_and(|at| {
                        horizontal_distance(member.pos[0], member.pos[2], at.x, at.z) <= *radius
                    })
            })
            .map(|(point, _)| *point)
    }
}

/// One player's mechanics state. Buffs deliberately outlive `SlideRuntime::stop`:
/// upstream clears the slide buff on scene/death cleanup, not on every slide end.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerMechanics {
    pub slide: SlideRuntime,
    pub(crate) slide_buffs: Vec<SlideBuff>,
}

/// A running shuffle. Runtime state is owned by the caller until `lib.rs` can
/// store it on `InstanceScript`; no global/thread-local state is hidden here.
#[derive(Debug, Clone)]
pub struct ShuffleRuntime {
    pub instance_id: i64,
    pub scene: i64,
    pub origin_ms: u64,
    pub actors: Vec<SceneActor>,
    pub bell_npc: i32,
    pub schedule: ShuffleSchedule,
    pub board: ShuffleBoard,
    cat_actor: Option<SceneActor>,
    cat_sent: bool,
    next_swap: usize,
    completed_swaps: usize,
    rings_shown: bool,
    said: bool,
    reaction_started: bool,
    say_speaker_uid: Option<u64>,
}

/// All externally visible work produced by one atomic helper call. Nothing is
/// sent while effects are being planned or preflighted.
#[derive(Debug, Clone, PartialEq)]
pub enum MechanicsEffect {
    SlideStart {
        player: i64,
        custom_datas: Vec<CustomData>,
        buff: Option<SlideBuff>,
    },
    SlideEnd {
        player: i64,
        custom_data: CustomData,
        end_skill: Option<i32>,
    },
    /// Cleanup is best effort per player: offline players still lose runtime
    /// state, but their buff/state packets cannot be delivered.
    SlideCleanup {
        player: i64,
        stop: Option<CustomData>,
        buffs: Vec<SlideBuff>,
    },
    ShuffleWalk {
        instance_id: i64,
        npc: i32,
        legs: Vec<ShuffleLeg>,
    },
    ShuffleSwap {
        instance_id: i64,
        bell_npc: i32,
        straight: Vec<ShuffleLeg>,
        round: Vec<ShuffleLeg>,
    },
    ShuffleActors {
        instance_id: i64,
        wanted: Vec<SceneActor>,
    },
    ShuffleSay {
        instance_id: i64,
        notify: SystemBoardCastMsgNtf,
    },
    /// A seek line carries the first active scene actor's UID, including when
    /// the actor list is empty (upstream's `FirstOrDefault()?.Uid ?? 0`).
    SeekSay {
        instance_id: i64,
        notify: SystemBoardCastMsgNtf,
    },
}

/// Two-phase world boundary. `preflight` must be pure and check every fallible
/// condition; `apply` is the infallible commit/enqueue half. `LoopState`'s
/// implementation only mutates memory and calls its existing non-panicking send
/// paths after preflight, so a rejected batch has no world effects.
pub trait ScriptedMechanicsWorld {
    fn mechanics_preflight(
        &mut self,
        effect: &MechanicsEffect,
        scene: i64,
        actors: &SceneActors,
    ) -> bool;

    fn mechanics_apply(&mut self, effect: &MechanicsEffect, scene: i64, actors: &mut SceneActors);
}

/// One due shelter callback. The caller performs the world warning/strike;
/// taking the event advances the clock exactly once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShelterEvent {
    pub instance_id: i64,
    pub scene: i64,
    pub shelter: Shelter,
    pub phase: ShelterPhase,
    pub due_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShelterPhase {
    Warn,
    Strike,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShelterRuntime {
    pub instance_id: i64,
    pub scene: i64,
    pub shelter: Shelter,
    pub phase: ShelterPhase,
    pub due_at_ms: u64,
}

/// Per-process mechanics state. Intended storage: one map on `InstanceScript`
/// for shuffles and shelters and one map in `LoopState` (role id -> player)
/// for slides.
#[derive(Debug, Default, Clone)]
pub struct MechanicsRuntime {
    pub players: HashMap<i64, PlayerMechanics>,
    pub shuffles: HashMap<i64, ShuffleRuntime>,
    pub shelters: HashMap<i64, ShelterRuntime>,
    pub seeks: HashMap<i64, SeekRuntime>,
    pub continuations: HashMap<i64, SceneContinuation>,
}

/// The owned custom-data keys a player can leave in a scene. Useful to callers
/// that persist `WorldState.CustomData`; clearing never touches unrelated keys.
pub fn slide_custom_data_ids(player: &PlayerMechanics) -> Vec<i64> {
    let mut ids = Vec::with_capacity(3);
    if player.slide.state.is_some() {
        ids.push(SLIDE_STATE_DATA);
    }
    if player.slide.speed.is_some() {
        ids.push(SLIDE_SPEED_DATA);
    }
    if player.slide.camera.is_some() {
        ids.push(SLIDE_CAMERA_DATA);
    }
    ids
}

/// Removes a player's slide custom data and returns exactly the removed keys.
/// This is the persistence-side cleanup interface; use [`MechanicsRuntime::clear_player`]
/// when live world effects (state 0 and buff removal) must also be dispatched.
pub fn clear_player_custom_data(player: &mut PlayerMechanics) -> Vec<i64> {
    let ids = slide_custom_data_ids(player);
    player.slide = SlideRuntime::default();
    ids
}

impl MechanicsRuntime {
    /// Arms a delayed transition from an explicit source/target pair. Repeating
    /// the same arm is idempotent and never extends the original deadline;
    /// conflicting targets fail closed. The deadline uses saturating arithmetic
    /// and is inclusive when polled.
    pub fn schedule_continuation(
        &mut self,
        instance_id: i64,
        from_scene: i64,
        to_scene: i64,
        delay_ms: u64,
        now_ms: u64,
    ) -> Option<SceneContinuation> {
        if instance_id <= 0 || from_scene <= 0 || to_scene <= 0 || from_scene == to_scene {
            return None;
        }
        let continuation = SceneContinuation {
            instance_id,
            from_scene,
            to_scene,
            due_at_ms: now_ms.saturating_add(delay_ms),
        };
        if let Some(existing) = self.continuations.get(&instance_id) {
            return (existing.from_scene == from_scene && existing.to_scene == to_scene)
                .then_some(*existing);
        }
        self.continuations.insert(instance_id, continuation);
        Some(continuation)
    }

    /// Returns due continuations in stable instance order without consuming
    /// them. Time before the deadline is not due.
    pub fn due_continuations(&self, now_ms: u64) -> Vec<SceneContinuation> {
        let mut due = self
            .continuations
            .values()
            .filter(|continuation| now_ms >= continuation.due_at_ms)
            .copied()
            .collect::<Vec<_>>();
        due.sort_by_key(|continuation| continuation.instance_id);
        due
    }

    /// Consumes a due continuation exactly once. Early, absent, repeated and
    /// source-scene-mismatched calls return `None` without consuming it.
    pub fn take_continuation(
        &mut self,
        instance_id: i64,
        from_scene: i64,
        now_ms: u64,
    ) -> Option<SceneContinuation> {
        let continuation = *self.continuations.get(&instance_id)?;
        (continuation.from_scene == from_scene && now_ms >= continuation.due_at_ms).then(|| {
            self.continuations.remove(&instance_id);
            continuation
        })
    }

    pub fn clear_continuation(&mut self, instance_id: i64) -> bool {
        self.continuations.remove(&instance_id).is_some()
    }

    /// Validates and arms one shelter clock. Repeating the same start is
    /// idempotent; a conflicting spec for a live instance fails closed. The
    /// first warning is due at `every_ms / 2`, matching upstream `StartShelter`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_shelter(
        &mut self,
        instance_id: i64,
        scene: i64,
        shelter: Shelter,
        actors: &[SceneActor],
        fight: &[FightSpawn],
        resolver: &impl ActorResolver,
        now_ms: u64,
    ) -> Option<()> {
        if instance_id <= 0 || scene <= 0 || !validate_shelter(actors, fight, &shelter, resolver) {
            return None;
        }
        if let Some(existing) = self.shelters.get(&instance_id) {
            return (existing.scene == scene && existing.shelter == shelter).then_some(());
        }
        self.shelters.insert(
            instance_id,
            ShelterRuntime {
                instance_id,
                scene,
                shelter,
                phase: ShelterPhase::Warn,
                due_at_ms: now_ms.saturating_add(shelter.every_ms / 2),
            },
        );
        Some(())
    }

    /// Returns due shelters in stable instance order without consuming them.
    /// Deadlines are inclusive; callers should use `take_due_shelter` to commit.
    pub fn due_shelters(&self, now_ms: u64) -> Vec<ShelterEvent> {
        let mut due = self
            .shelters
            .values()
            .filter(|runtime| now_ms >= runtime.due_at_ms)
            .map(|runtime| ShelterEvent {
                instance_id: runtime.instance_id,
                scene: runtime.scene,
                shelter: runtime.shelter,
                phase: runtime.phase,
                due_at_ms: runtime.due_at_ms,
            })
            .collect::<Vec<_>>();
        due.sort_by_key(|event| event.instance_id);
        due
    }

    /// Consumes one due callback and schedules the next phase from now, like
    /// upstream's recursive `StepLater`: warning -> strike after `warn_ms`,
    /// strike -> warning after `every_ms - warn_ms`. Early, absent and repeated
    /// calls return `None`; no catch-up burst is emitted after a delayed tick.
    pub fn take_due_shelter(&mut self, instance_id: i64, now_ms: u64) -> Option<ShelterEvent> {
        let runtime = self.shelters.get(&instance_id)?;
        if now_ms < runtime.due_at_ms {
            return None;
        }
        let event = ShelterEvent {
            instance_id: runtime.instance_id,
            scene: runtime.scene,
            shelter: runtime.shelter,
            phase: runtime.phase,
            due_at_ms: runtime.due_at_ms,
        };
        let (phase, delay_ms) = match runtime.phase {
            ShelterPhase::Warn => (ShelterPhase::Strike, runtime.shelter.warn_ms),
            ShelterPhase::Strike => (
                ShelterPhase::Warn,
                runtime.shelter.every_ms - runtime.shelter.warn_ms,
            ),
        };
        let runtime = self.shelters.get_mut(&instance_id)?;
        runtime.phase = phase;
        runtime.due_at_ms = now_ms.saturating_add(delay_ms);
        Some(event)
    }

    /// Clears all per-instance delayed work. Player slide cleanup remains the
    /// caller's existing `clear_player` responsibility.
    pub fn clear_instance(&mut self, instance_id: i64) {
        self.shuffles.remove(&instance_id);
        self.shelters.remove(&instance_id);
        self.seeks.remove(&instance_id);
        self.continuations.remove(&instance_id);
    }

    /// Starts slides for all distinct players as one transaction. Duplicate
    /// starts intentionally re-emit commands, matching `StartSlideAsync`.
    pub fn start_slides(
        &mut self,
        players: &[i64],
        slide: &Slide,
        resolver: &impl ActorResolver,
        world: &mut impl ScriptedMechanicsWorld,
        scene: i64,
    ) -> Option<Vec<MechanicsEffect>> {
        if !validate_slide(slide, resolver) {
            return None;
        }
        let mut players = players.to_vec();
        players.sort_unstable();
        players.dedup();
        let mut next = self.clone();
        let mut effects = Vec::with_capacity(players.len());
        for &player in &players {
            let state = next.players.entry(player).or_default();
            let effect = state.slide.start(slide, resolver, player)?;
            if let Some(buff) = effect.buff {
                state.slide_buffs.push(buff);
            }
            effects.push(MechanicsEffect::SlideStart {
                player,
                custom_datas: effect.custom_datas,
                buff: effect.buff,
            });
        }
        dispatch_atomic(world, scene, &mut SceneActors::new(), &effects)?;
        self.players = next.players;
        Some(effects)
    }

    /// Ends only players that are still sliding. An invalid end-skill row fails
    /// the whole batch closed before any state changes or packets.
    pub fn end_slides(
        &mut self,
        players: &[i64],
        slide: &Slide,
        resolver: &impl ActorResolver,
        world: &mut impl ScriptedMechanicsWorld,
        scene: i64,
    ) -> Option<Vec<MechanicsEffect>> {
        if slide.end_skill != 0 && !resolver.has_skill(slide.end_skill) {
            return None;
        }
        let mut next = self.clone();
        let mut effects = Vec::new();
        for &player in players {
            let Some(state) = next.players.get_mut(&player) else {
                continue;
            };
            let Some(end) = state.slide.end(slide) else {
                continue;
            };
            effects.push(MechanicsEffect::SlideEnd {
                player,
                custom_data: end.custom_data,
                end_skill: end.end_skill,
            });
        }
        dispatch_atomic(world, scene, &mut SceneActors::new(), &effects)?;
        self.players = next.players;
        Some(effects)
    }

    /// Stops slides and removes their granted buffs/custom data. A disconnected
    /// player is not an error: cleanup always commits locally, while delivery is
    /// best effort. Repeated cleanup is a no-op.
    pub fn clear_player(
        &mut self,
        player: i64,
        world: &mut impl ScriptedMechanicsWorld,
        scene: i64,
    ) -> Vec<MechanicsEffect> {
        let Some(mut state) = self.players.remove(&player) else {
            return Vec::new();
        };
        let stop = state.slide.stop();
        let buffs = std::mem::take(&mut state.slide_buffs);
        let effect = MechanicsEffect::SlideCleanup {
            player,
            stop,
            buffs,
        };
        world.mechanics_apply(&effect, scene, &mut SceneActors::new());
        vec![effect]
    }

    /// Starts one shuffle. The cat is materialized with the initial (rings held
    /// back) actor set. Repeating a start for the same instance is a no-op.
    #[allow(clippy::too_many_arguments)]
    pub fn start_shuffle(
        &mut self,
        instance_id: i64,
        scene: i64,
        actors: &[SceneActor],
        shuffle: &Shuffle,
        resolver: &impl ActorResolver,
        now_ms: u64,
        live_actors: &mut SceneActors,
        world: &mut impl ScriptedMechanicsWorld,
    ) -> Option<Vec<MechanicsEffect>> {
        if self.shuffles.contains_key(&instance_id) {
            return Some(Vec::new());
        }
        let schedule = shuffle.schedule(actors, resolver)?;
        let board = ShuffleBoard::start(actors, shuffle)?;
        let mut wanted = shuffle_step_actors(actors, shuffle, false);
        let cat_actor = schedule.cat.as_ref().and_then(|cat| {
            if wanted
                .iter()
                .any(|actor| actor.npc == cat.npc && actor.point == cat.from)
            {
                return None;
            }
            Some(SceneActor {
                npc: cat.npc,
                point: cat.from,
                buffs: Vec::new(),
                offset: [0.0, 0.0],
                companion: false,
            })
        });
        if let Some(cat) = &cat_actor {
            wanted.push(cat.clone());
        }
        // Always sync the initial set, even without a cat, so this helper is
        // self-contained and a bad actor spec cannot leave a half-started round.
        let effects = vec![MechanicsEffect::ShuffleActors {
            instance_id,
            wanted,
        }];
        dispatch_atomic(world, scene, live_actors, &effects)?;
        self.shuffles.insert(
            instance_id,
            ShuffleRuntime {
                instance_id,
                scene,
                origin_ms: now_ms,
                actors: actors.to_vec(),
                bell_npc: shuffle.bell,
                schedule,
                board,
                cat_actor,
                cat_sent: false,
                next_swap: 0,
                completed_swaps: 0,
                rings_shown: false,
                said: false,
                reaction_started: false,
                say_speaker_uid: None,
            },
        );
        Some(effects)
    }

    /// Sends a shuffle step's authored opening reaction lines once. The speaker
    /// uid is retained for the later "which Bell?" line, matching the evidenced
    /// 1022 `MsgSource.Npc` shape. A repeated call is a no-op; a failed preflight
    /// leaves `reaction_started` clear so the caller can retry.
    pub fn start_shuffle_reaction(
        &mut self,
        instance_id: i64,
        actors: &[SceneActor],
        mechanics: &StepMechanics,
        resolver: &impl ActorResolver,
        live_actors: &mut SceneActors,
        world: &mut impl ScriptedMechanicsWorld,
    ) -> Option<bool> {
        let runtime = self.shuffles.get(&instance_id)?;
        if runtime.reaction_started {
            return Some(false);
        }
        let reaction = mechanics.reaction.as_ref()?;
        if mechanics.shuffle.is_none() || !validate_reaction(actors, mechanics, resolver) {
            return None;
        }
        let mut speakers = live_actors
            .active()
            .iter()
            .filter(|actor| actor.npc() == reaction.speaker);
        let speaker = speakers.next()?;
        if speakers.next().is_some() {
            return None;
        }
        let speaker_uid = speaker.uid;
        let plan = plan_reaction(
            actors,
            mechanics,
            ReactionEvent::Start,
            speaker_uid,
            None,
            live_actors,
            resolver,
        )?;
        let effects: Vec<MechanicsEffect> = plan
            .chats
            .into_iter()
            .map(|notify| MechanicsEffect::ShuffleSay {
                instance_id,
                notify,
            })
            .collect();
        let scene = runtime.scene;
        dispatch_atomic(world, scene, live_actors, &effects)?;
        let runtime = self.shuffles.get_mut(&instance_id)?;
        runtime.reaction_started = true;
        runtime.say_speaker_uid = Some(speaker_uid);
        Some(true)
    }

    /// Advances one shuffle to `now_ms`. Due events use inclusive boundaries;
    /// time before the origin emits nothing. A failed preflight keeps the entire
    /// previous runtime so the same due events can be retried on a later tick.
    pub fn advance_shuffle(
        &mut self,
        instance_id: i64,
        now_ms: u64,
        live_actors: &mut SceneActors,
        world: &mut impl ScriptedMechanicsWorld,
    ) -> Option<Vec<MechanicsEffect>> {
        let previous = self.shuffles.get(&instance_id)?;
        let scene = previous.scene;
        let elapsed = i64::try_from(now_ms.saturating_sub(previous.origin_ms)).ok()?;
        let mut next = previous.clone();
        let mut effects = Vec::new();
        if let Some(cat) = &next.schedule.cat {
            if !next.cat_sent && elapsed >= cat.walk_start_ms {
                effects.push(MechanicsEffect::ShuffleWalk {
                    instance_id,
                    npc: cat.npc,
                    legs: cat.legs.clone(),
                });
                next.cat_sent = true;
            }
        }
        while next.next_swap < next.schedule.swaps.len() {
            let swap = next.schedule.swaps[next.next_swap].clone();
            if elapsed < swap.start_ms {
                break;
            }
            effects.push(MechanicsEffect::ShuffleSwap {
                instance_id,
                bell_npc: next.bell_npc,
                straight: swap.straight,
                round: swap.round,
            });
            next.next_swap += 1;
        }
        while next.completed_swaps < next.schedule.swaps.len() {
            let swap = &next.schedule.swaps[next.completed_swaps];
            if elapsed < swap.start_ms.saturating_add(swap.duration_ms) {
                break;
            }
            next.board.apply_swap(swap.from, swap.to)?;
            next.completed_swaps += 1;
        }
        if !next.rings_shown && elapsed >= next.schedule.rings_at_ms {
            next.board.show_rings();
            next.rings_shown = true;
            let mut wanted = next.actors.clone();
            if let Some(cat) = &next.cat_actor {
                if !wanted.iter().any(|actor| actor.id() == cat.id()) {
                    wanted.push(cat.clone());
                }
            }
            effects.push(MechanicsEffect::ShuffleActors {
                instance_id,
                wanted,
            });
        }
        if !next.said && elapsed >= next.schedule.say_at_ms {
            effects.push(MechanicsEffect::ShuffleSay {
                instance_id,
                notify: shuffle_say_notify(
                    next.schedule.say,
                    i64::try_from(next.say_speaker_uid.unwrap_or(0)).unwrap_or(i64::MAX),
                ),
            });
            next.said = true;
        }
        dispatch_atomic(world, scene, live_actors, &effects)?;
        self.shuffles.insert(instance_id, next);
        Some(effects)
    }

    /// Drops all schedule state. Actor destruction remains the existing
    /// `destroy_scripted_actors` path, shared with step/scene cleanup.
    pub fn clear_shuffle(&mut self, instance_id: i64) -> bool {
        self.shuffles.remove(&instance_id).is_some()
    }
}

pub(crate) fn dispatch_atomic(
    world: &mut impl ScriptedMechanicsWorld,
    scene: i64,
    actors: &mut SceneActors,
    effects: &[MechanicsEffect],
) -> Option<()> {
    if effects
        .iter()
        .any(|effect| !world.mechanics_preflight(effect, scene, actors))
    {
        return None;
    }
    for effect in effects {
        world.mechanics_apply(effect, scene, actors);
    }
    Some(())
}

/// Parses the two evidenced scene-level clear fields. Negative, fractional,
/// overflowing and wrongly typed values fail closed; zero/false are valid.
pub fn parse_scene_clear_policy(value: &Value) -> Option<SceneClearPolicy> {
    value.as_object()?;
    let continue_after_ms = match value.get("continueAfterMs") {
        None => 0,
        Some(delay) => delay.as_u64()?,
    };
    let leaves_after_clear = match value.get("leavesAfterClear") {
        None => false,
        Some(leaves) => leaves.as_bool()?,
    };
    // No reconstructed scene combines a delayed continuation with explicit
    // post-clear leaving; do not invent which transition wins.
    if continue_after_ms > 0 && leaves_after_clear {
        return None;
    }
    Some(SceneClearPolicy {
        continue_after_ms,
        leaves_after_clear,
    })
}

pub(crate) fn parse_scene(id: Option<i64>, value: &Value) -> Option<ScriptedScene> {
    let id = id.filter(|id| *id > 0)?;
    let continues_to = match value.get("continuesTo") {
        None => 0,
        Some(target) => {
            let target = target.as_i64()?;
            if target < 0 || target == id {
                return None;
            }
            target
        }
    };
    let clear_policy = parse_scene_clear_policy(value)?;
    let mut steps = Vec::new();
    for value in value["steps"].as_array()? {
        let unsupported = ["rideAfter", "driveAfter", "companions"]
            .iter()
            .any(|key| value.get(*key).is_some());
        if unsupported {
            return None;
        }
        let mechanics = parse_step_mechanics(value)?;
        let listed_actors = parse_actors(value.get("actors"))?;
        let actors: Vec<SceneActor> = listed_actors
            .iter()
            .filter(|actor| !actor.companion)
            .cloned()
            .collect();
        let companions = listed_actors
            .into_iter()
            .filter(|actor| actor.companion)
            .collect();
        let complete = parse_triggers(value.get("complete"))?;
        let ignore = parse_triggers(value.get("ignore"))?;
        let seek = mechanics.seek.clone();
        if seek.is_some()
            && (seek.as_ref().is_some_and(|seek| {
                seek.rounds <= 0 || !seek.searched_radius.is_finite() || seek.searched_radius < 0.0
            }) || actors.is_empty()
                || complete.is_empty()
                || complete.iter().any(|trigger| {
                    trigger.kind != TriggerKind::Point
                        || !trigger.radius.is_finite()
                        || trigger.radius <= 0.0
                })
                || mechanics.slide.is_some()
                || mechanics.shuffle.is_some()
                || mechanics.reaction.is_some()
                || mechanics.shelter.is_some()
                || value.get("all").and_then(Value::as_bool).unwrap_or(false))
        {
            return None;
        }
        if !validate_ignore_triggers(&ignore) {
            return None;
        }
        for (index, completion) in complete.iter().enumerate() {
            if complete[..index]
                .iter()
                .any(|existing| existing.same_rule_as(completion))
            {
                return None;
            }
        }
        if complete.iter().any(|completion| {
            ignore
                .iter()
                .any(|ignored| completion.same_rule_as(ignored))
        }) {
            return None;
        }
        let mut fight = Vec::new();
        for spawn in value
            .get("fight")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let route = match spawn.get("route") {
                None => None,
                Some(route) => {
                    let route = route.as_i64()?;
                    (route != 0).then_some(route)
                }
            };
            let point = if route.is_some() {
                spawn.get("point").and_then(Value::as_i64).unwrap_or(0)
            } else {
                spawn.get("point")?.as_i64()?
            };
            fight.push(FightSpawn {
                npc: i32::try_from(spawn.get("npc")?.as_i64()?).ok()?,
                point,
                route,
            });
        }
        if complete.is_empty() && fight.is_empty() {
            return None;
        }
        let hold_after_ms = value
            .get("holdAfterMs")
            .and_then(Value::as_i64)
            .or_else(|| {
                value
                    .get("after")
                    .and_then(|after| after.get("hold"))
                    .and_then(Value::as_i64)
            })
            .unwrap_or(0);
        if !(0..=60_000).contains(&hold_after_ms) {
            return None;
        }
        steps.push(ScriptedStep {
            quest: value.get("quest")?.as_i64()?,
            stage: value.get("stage")?.as_str()?.into(),
            story: value.get("story").and_then(Value::as_i64).unwrap_or(0),
            complete,
            ignore,
            actors,
            companions,
            teleport_after: value
                .get("after")
                .and_then(|after| after.get("teleport"))
                .and_then(Value::as_i64)
                .unwrap_or(0),
            fight,
            mechanics,
            all: value.get("all").and_then(Value::as_bool).unwrap_or(false),
            hold_after_ms: hold_after_ms as u64,
        });
    }
    if let Some(last) = steps.last_mut() {
        last.mechanics.clear_policy = clear_policy;
    }
    (!steps.is_empty()).then_some(ScriptedScene {
        id,
        name: value.get("name")?.as_str()?.into(),
        steps,
        continues_to,
    })
}

/// Parses a step's `actors` array. Unknown actor fields (including any future
/// actor type not modelled here), invalid ids/buffs/offsets and duplicate
/// `(npc, point)` actor ids fail closed.
pub fn parse_actors(value: Option<&Value>) -> Option<Vec<SceneActor>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let mut seen = HashSet::new();
    let mut actors = Vec::new();
    for actor in value.as_array()? {
        let actor = parse_actor(actor)?;
        if !seen.insert(actor.id()) {
            return None;
        }
        actors.push(actor);
    }
    Some(actors)
}

fn parse_actor(value: &Value) -> Option<SceneActor> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "npc" | "point" | "buffs" | "companion" | "offset" | "why"
        )
    }) {
        return None;
    }
    if value.get("why").is_some_and(|why| !why.is_string()) {
        return None;
    }
    let npc = i32::try_from(value.get("npc")?.as_i64()?).ok()?;
    let point = value.get("point")?.as_i64()?;
    if npc <= 0 || point <= 0 {
        return None;
    }
    let companion = match value.get("companion") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    let mut buffs = Vec::new();
    let mut seen_buffs = HashSet::new();
    if let Some(list) = value.get("buffs") {
        for buff in list.as_array()? {
            let buff = i32::try_from(buff.as_i64()?).ok()?;
            if buff <= 0 || !seen_buffs.insert(buff) {
                return None;
            }
            buffs.push(buff);
        }
    }
    let offset = match value.get("offset") {
        None => [0.0, 0.0],
        Some(offset) => {
            let pair = offset.as_array()?;
            if pair.len() != 2 {
                return None;
            }
            let x = pair[0].as_f64()? as f32;
            let z = pair[1].as_f64()? as f32;
            if !x.is_finite() || !z.is_finite() {
                return None;
            }
            [x, z]
        }
    };
    Some(SceneActor {
        npc,
        point,
        buffs,
        offset,
        companion,
    })
}

fn json_i32(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok()
}

fn parse_why(value: &Value) -> Option<()> {
    match value.get("why") {
        None => Some(()),
        Some(why) => why.is_string().then_some(()),
    }
}

/// Parses a step's `slide` object. The required `side`/`down` and optional
/// `endSkill`/`camera`/`buff` are i32 values (defaulting to 0 when absent);
/// unknown keys, missing required fields and non-integers fail closed.
pub fn parse_slide(value: &Value) -> Option<Slide> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "side" | "down" | "endSkill" | "camera" | "buff" | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let side_cm = json_i32(value.get("side")?)?;
    let down_cm = json_i32(value.get("down")?)?;
    let optional = |key: &str| -> Option<i32> {
        match value.get(key) {
            None => Some(0),
            Some(field) => json_i32(field),
        }
    };
    Some(Slide {
        side_cm,
        down_cm,
        end_skill: optional("endSkill")?,
        camera: optional("camera")?,
        buff: optional("buff")?,
    })
}

/// Parses a step's `shuffle` object. Required fields follow upstream
/// `ParseShuffle` (`bell`, `hidden`, `swaps`, `lanes`, `speed`, `after`,
/// `say`, `ring`); `cat` is optional but must carry both `npc` and `from`
/// when present. Unknown keys and malformed values fail closed.
pub fn parse_shuffle(value: &Value) -> Option<Shuffle> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "bell"
                | "hidden"
                | "swaps"
                | "lanes"
                | "speed"
                | "after"
                | "say"
                | "ring"
                | "cat"
                | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let mut swaps = Vec::new();
    for swap in value.get("swaps")?.as_array()? {
        let pair = swap.as_array()?;
        if pair.len() != 2 {
            return None;
        }
        swaps.push((pair[0].as_i64()?, pair[1].as_i64()?));
    }
    let mut lanes = HashMap::new();
    for (key, lane) in value.get("lanes")?.as_object()? {
        let point = key.parse::<i64>().ok()?;
        lanes.insert(point, lane.as_i64()?);
    }
    let mut after = Vec::new();
    for npc in value.get("after")?.as_array()? {
        after.push(json_i32(npc)?);
    }
    let (cat_npc, cat_from) = match value.get("cat") {
        None => (0, 0),
        Some(cat) => {
            let cat = cat.as_object()?;
            if cat
                .keys()
                .any(|key| !matches!(key.as_str(), "npc" | "from" | "why"))
            {
                return None;
            }
            parse_why(value.get("cat")?)?;
            (json_i32(cat.get("npc")?)?, cat.get("from")?.as_i64()?)
        }
    };
    Some(Shuffle {
        bell: json_i32(value.get("bell")?)?,
        hidden: value.get("hidden")?.as_i64()?,
        swaps,
        lanes,
        speed_cm: json_i32(value.get("speed")?)?,
        after,
        say: json_i32(value.get("say")?)?,
        ring: json_i32(value.get("ring")?)?,
        cat_npc,
        cat_from,
    })
}

/// Parses a shelter block. All fields are required except the explanatory
/// `why`; unknown keys, non-positive ids, non-integer/overflowing times and
/// non-finite or non-positive geometry fail closed.
pub fn parse_shelter(value: &Value) -> Option<Shelter> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "boss" | "cover" | "tip" | "skill" | "everyMs" | "warnMs" | "width" | "depth" | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let shelter = Shelter {
        boss: json_i32(value.get("boss")?)?,
        cover: json_i32(value.get("cover")?)?,
        tip: json_i32(value.get("tip")?)?,
        skill: value.get("skill")?.as_i64()?,
        every_ms: value.get("everyMs")?.as_u64()?,
        warn_ms: value.get("warnMs")?.as_u64()?,
        width: value.get("width")?.as_f64()? as f32,
        depth: value.get("depth")?.as_f64()? as f32,
    };
    validate_shelter_shape(&shelter).then_some(shelter)
}

fn validate_shelter_shape(shelter: &Shelter) -> bool {
    shelter.boss > 0
        && shelter.cover > 0
        && shelter.tip > 0
        && shelter.skill > 0
        && shelter.every_ms > shelter.warn_ms
        && shelter.width.is_finite()
        && shelter.width > 0.0
        && shelter.depth.is_finite()
        && shelter.depth > 0.0
}

/// Parses a seek block strictly. All fields are required; the explanatory
/// `why` must be a string, chats are i32 ids, and the radius is a finite f64.
pub fn parse_seek(value: &Value) -> Option<Seek> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "rounds"
                | "searchedRadius"
                | "opening"
                | "round"
                | "countdown"
                | "longer"
                | "won"
                | "found"
                | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let radius = value.get("searchedRadius")?.as_f64()? as f32;
    if !radius.is_finite() {
        return None;
    }
    let mut opening = Vec::new();
    for chat in value.get("opening")?.as_array()? {
        opening.push(json_i32(chat)?);
    }
    Some(Seek {
        rounds: json_i32(value.get("rounds")?)?,
        searched_radius: radius,
        opening,
        round: json_i32(value.get("round")?)?,
        countdown: json_i32(value.get("countdown")?)?,
        longer: json_i32(value.get("longer")?)?,
        won: json_i32(value.get("won")?)?,
        found: json_i32(value.get("found")?)?,
    })
}

/// Parses the slide/shuffle/reaction/shelter blocks of a step object, if
/// present. Other step fields are left to [`parse_scene`]; a malformed block
/// fails closed.
pub fn parse_step_mechanics(value: &Value) -> Option<StepMechanics> {
    value.as_object()?;
    let guides = match value.get("guides") {
        None => None,
        Some(guides) => Some(parse_guides(guides)?),
    };
    let cannon = match value.get("cannon") {
        None => None,
        Some(cannon) => Some(parse_cannon(cannon)?),
    };
    let ride = parse_ride(value.get("after"))?;
    let slide = match value.get("slide") {
        None => None,
        Some(slide) => Some(parse_slide(slide)?),
    };
    let shuffle = match value.get("shuffle") {
        None => None,
        Some(shuffle) => Some(parse_shuffle(shuffle)?),
    };
    let reaction = match value.get("react") {
        None => None,
        Some(reaction) => Some(parse_reaction(reaction)?),
    };
    let shelter = match value.get("shelter") {
        None => None,
        Some(shelter) => Some(parse_shelter(shelter)?),
    };
    let seek = match value.get("seek") {
        None => None,
        Some(seek) => Some(parse_seek(seek)?),
    };
    Some(StepMechanics {
        guides,
        cannon,
        ride,
        slide,
        shuffle,
        reaction,
        shelter,
        seek,
        clear_policy: SceneClearPolicy::default(),
    })
}

fn parse_ride(value: Option<&Value>) -> Option<Option<Ride>> {
    let Some(value) = value else {
        return Some(None);
    };
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "ride" | "drive" | "alone" | "speed" | "teleport" | "hold" | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let route = match object.get("ride") {
        None => 0,
        Some(route) => {
            let route = route.as_i64()?;
            if route < 0 {
                return None;
            }
            route
        }
    };
    let drive_to = match object.get("drive") {
        None => 0,
        Some(drive) => {
            let drive = drive.as_i64()?;
            if drive < 0 {
                return None;
            }
            drive
        }
    };
    let alone = match object.get("alone") {
        None => false,
        Some(alone) => alone.as_bool()?,
    };
    let speed_percent = match object.get("speed") {
        None => 100,
        Some(speed) => json_i32(speed)?,
    };
    for key in ["teleport", "hold"] {
        if object
            .get(key)
            .is_some_and(|value| value.as_i64().is_none_or(|id| id < 0))
        {
            return None;
        }
    }
    if object
        .get("hold")
        .and_then(Value::as_i64)
        .is_some_and(|hold| hold > 60_000)
    {
        return None;
    }
    if route == 0 && drive_to == 0 {
        if alone || object.contains_key("speed") {
            return None;
        }
        return Some(None);
    }
    if alone && route == 0 || speed_percent <= 0 {
        return None;
    }
    Some(Some(Ride {
        route,
        drive_to,
        alone,
        speed_percent,
    }))
}

fn parse_cannon(value: &Value) -> Option<Cannon> {
    let object = value.as_object()?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "interaction" | "fire" | "why"))
    {
        return None;
    }
    parse_why(value)?;
    let interaction = value.get("interaction")?.as_i64()?;
    let fire = json_i32(value.get("fire")?)?;
    let interaction = i32::try_from(interaction).ok()?;
    (interaction > 0 && fire > 0).then_some(Cannon {
        interaction: i64::from(interaction),
        fire,
    })
}

fn parse_guides(value: &Value) -> Option<Vec<i64>> {
    let object = value.as_object()?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "routes" | "why"))
    {
        return None;
    }
    parse_why(value)?;
    let mut routes = Vec::new();
    let mut seen = HashSet::new();
    for route in value.get("routes")?.as_array()? {
        let route = route.as_i64()?;
        if route <= 0 || !seen.insert(route) {
            return None;
        }
        routes.push(route);
    }
    Some(routes)
}

fn parse_reaction(value: &Value) -> Option<StepReaction> {
    let object = value.as_object()?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "speaker" | "start" | "ignored" | "complete" | "why"
        )
    }) {
        return None;
    }
    parse_why(value)?;
    let mut start = Vec::new();
    for chat in value.get("start")?.as_array()? {
        start.push(json_i32(chat)?);
    }
    Some(StepReaction {
        speaker: json_i32(value.get("speaker")?)?,
        start,
        ignored: parse_reaction_effect(value.get("ignored")?)?,
        complete: parse_reaction_effect(value.get("complete")?)?,
    })
}

fn parse_reaction_effect(value: &Value) -> Option<ReactionEffect> {
    let object = value.as_object()?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "say" | "buff" | "on"))
    {
        return None;
    }
    Some(ReactionEffect {
        say: json_i32(value.get("say")?)?,
        buff: json_i32(value.get("buff")?)?,
        on: json_i32(value.get("on")?)?,
    })
}

fn parse_triggers(value: Option<&Value>) -> Option<Vec<Trigger>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let mut triggers = Vec::new();
    for value in value.as_array()? {
        let kinds = ["region", "point", "plot", "message", "interaction"]
            .iter()
            .filter(|key| value.get(**key).is_some())
            .count();
        if kinds != 1 {
            return None;
        }
        let (kind, id, interaction) = if let Some(id) = value.get("region") {
            (TriggerKind::Region, id.as_i64()?, false)
        } else if let Some(id) = value.get("point") {
            (TriggerKind::Point, id.as_i64()?, false)
        } else if let Some(id) = value.get("plot") {
            (TriggerKind::Plot, id.as_i64()?, false)
        } else if let Some(id) = value.get("interaction") {
            (TriggerKind::Message, id.as_i64()?, true)
        } else {
            let id = value.get("message")?;
            (TriggerKind::Message, id.as_i64()?, false)
        };
        let radius = value.get("radius").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        if id <= 0 || !radius.is_finite() || radius < 0.0 || (interaction && radius != 0.0) {
            return None;
        }
        triggers.push(Trigger {
            kind,
            id,
            radius,
            interaction,
        });
    }
    Some(triggers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, Clone)]
    struct TestWorld {
        npcs: HashMap<i32, i64>,
        points: HashSet<i64>,
        point_pos: HashMap<i64, MapPoint>,
        buffs: HashSet<i32>,
        chats: HashSet<i32>,
        skills: HashSet<i32>,
        speeds: HashMap<i32, i32>,
        guide_routes: HashSet<i64>,
    }

    impl ActorResolver for TestWorld {
        fn npc_type(&self, npc: i32) -> Option<i64> {
            self.npcs.get(&npc).copied()
        }

        fn has_point(&self, point: i64) -> bool {
            self.points.contains(&point)
        }

        fn has_buff(&self, buff: i32) -> bool {
            self.buffs.contains(&buff)
        }

        fn has_guide_route(&self, route: i64) -> bool {
            self.guide_routes.contains(&route)
        }

        fn has_chat(&self, chat: i32) -> bool {
            self.chats.contains(&chat)
        }

        fn has_skill(&self, skill: i32) -> bool {
            self.skills.contains(&skill)
        }

        fn scene_point(&self, point: i64) -> Option<MapPoint> {
            self.point_pos.get(&point).copied()
        }

        fn npc_speed_cm(&self, npc: i32) -> Option<i32> {
            self.speeds.get(&npc).copied()
        }

        fn placement(&self, point: i64, offset: [f32; 2]) -> Option<ActorPlacement> {
            if !self.points.contains(&point) {
                return None;
            }
            let point = *self.point_pos.get(&point)?;
            actor_placement(point, offset)
        }

        fn buff_duration_ms(&self, _buff: i32) -> Option<i64> {
            Some(10_000)
        }

        fn buff_group(&self, buff: i32) -> Option<i64> {
            Some(i64::from(buff))
        }
    }

    fn test_world() -> TestWorld {
        TestWorld {
            npcs: HashMap::from([(10, 1), (20, 2), (30, 3)]),
            points: HashSet::from([1, 2, 3, 4]),
            point_pos: HashMap::from([
                (
                    1,
                    MapPoint {
                        x: 10.0,
                        y: 1.0,
                        z: 20.0,
                        face: 90.0,
                    },
                ),
                (
                    2,
                    MapPoint {
                        x: -5.0,
                        y: 2.0,
                        z: 7.0,
                        face: 0.0,
                    },
                ),
                (
                    3,
                    MapPoint {
                        x: 30.0,
                        y: 3.0,
                        z: 40.0,
                        face: 180.0,
                    },
                ),
            ]),
            buffs: HashSet::from([100, 200, 300]),
            chats: HashSet::from([500]),
            skills: HashSet::from([600]),
            speeds: HashMap::from([(10, 140), (400133, 500)]),
            guide_routes: HashSet::from([25, 33]),
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum FakeEvent {
        Spawn {
            uid: u64,
            kind: ActorKind,
            pos: [f32; 3],
            buffs: Vec<i32>,
        },
        Destroy {
            uid: u64,
            pos: [f32; 3],
        },
        Buffs {
            uid: u64,
            buffs: Vec<i32>,
            added: Vec<i32>,
            removed_guids: Vec<i64>,
        },
    }

    #[derive(Debug, Default)]
    struct FakeWorld {
        events: Vec<FakeEvent>,
        aoi: HashSet<aoi::Entity>,
    }

    impl SceneActorWorld for FakeWorld {
        fn actor_spawned(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            actor: &SceneActorInstance,
            placement: ActorPlacement,
            buffs: &[ActorBuff],
        ) {
            self.aoi.insert(actor_aoi_entity(actor));
            self.events.push(FakeEvent::Spawn {
                uid: actor.uid,
                kind: actor.kind,
                pos: placement.pos,
                buffs: buffs.iter().map(|buff| buff.config_id).collect(),
            });
        }

        fn actor_destroyed(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            actor: &SceneActorInstance,
            placement: ActorPlacement,
        ) {
            self.aoi.remove(&actor_aoi_entity(actor));
            self.events.push(FakeEvent::Destroy {
                uid: actor.uid,
                pos: placement.pos,
            });
        }

        fn actor_buffs_changed(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            actor: &SceneActorInstance,
            _placement: ActorPlacement,
            buffs: &[ActorBuff],
            delta: &ActorBuffDelta,
        ) {
            self.events.push(FakeEvent::Buffs {
                uid: actor.uid,
                buffs: buffs.iter().map(|buff| buff.config_id).collect(),
                added: delta.added.iter().map(|buff| buff.config_id).collect(),
                removed_guids: delta.removed_guids.clone(),
            });
        }
    }

    fn actor(npc: i32, point: i64, buffs: &[i32]) -> SceneActor {
        SceneActor {
            npc,
            point,
            buffs: buffs.to_vec(),
            offset: [0.0, 0.0],
            companion: false,
        }
    }

    #[test]
    fn embedded_catalog_loads_supported_scene_and_skips_complex_ones() {
        let catalog = ScriptedCatalog::load();
        assert!(!catalog.is_empty());
        assert!(catalog.get(1000201).is_some());
        assert!(catalog.get(3120402).is_some());
        assert!(catalog.get(3120703).is_some());
        let scene = catalog.get(1011301).unwrap();
        assert_eq!(scene.steps.len(), 2);
        assert_eq!(scene.steps[0].complete[0].kind, TriggerKind::Point);
        assert_eq!(scene.steps[0].complete[0].radius, 17.0);
        assert_eq!(scene.steps[1].fight[0].npc, 5300003);
    }

    #[test]
    fn embedded_catalog_tracks_remaining_script_gaps() {
        let catalog = ScriptedCatalog::load();
        for scene in [
            1000201, 1000301, 1000401, 1000501, 1010601, 1022001, 1051001, 3120402, 3120702,
            3120703, 1011301, 3120802,
        ] {
            assert!(
                catalog.get(scene).is_some(),
                "supported scene {scene} rejected"
            );
        }
        assert!(!catalog.is_rejected(1000301));
        let deniro = catalog.get(1000301).unwrap();
        assert_eq!(deniro.continues_to, 1000401);
        assert_eq!(deniro.continue_after_ms(), 3_000);
        assert_eq!(
            deniro.steps[2].mechanics.ride,
            Some(Ride {
                route: 35,
                drive_to: 0,
                alone: true,
                speed_percent: 150,
            })
        );
        assert_eq!(
            deniro.steps[3].mechanics.ride,
            Some(Ride {
                route: 0,
                drive_to: 31,
                alone: false,
                speed_percent: 150,
            })
        );
        let payon = catalog.get(1022001).unwrap();
        assert!(payon.steps[1].actors.is_empty());
        assert_eq!(
            payon.steps[1]
                .companions
                .iter()
                .map(|actor| (actor.npc, actor.point))
                .collect::<Vec<_>>(),
            vec![(5300086, 21), (5300087, 23)]
        );
    }

    #[test]
    fn guides_parse_validate_and_select_only_the_current_step() {
        let valid = json!({"routes":[25,33],"why":"authored"});
        assert_eq!(parse_guides(&valid), Some(vec![25, 33]));
        assert_eq!(parse_guides(&json!({"routes":[]})), Some(Vec::new()));
        for invalid in [
            json!({"routes":[25,25]}),
            json!({"routes":[0]}),
            json!({"routes":[-1]}),
            json!({"routes":[25.5]}),
            json!({"routes":[25],"unknown":true}),
            json!({}),
        ] {
            assert!(parse_guides(&invalid).is_none(), "accepted {invalid}");
        }
        let mechanics = parse_step_mechanics(&json!({
            "guides":{"routes":[25]},
            "complete":[{"point":1}]
        }))
        .unwrap();
        assert!(validate_step_mechanics(&[], &mechanics, &test_world()));
        let missing = parse_step_mechanics(&json!({
            "guides":{"routes":[26]},
            "complete":[{"point":1}]
        }))
        .unwrap();
        assert!(!validate_step_mechanics(&[], &missing, &test_world()));

        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let scene = parse_scene(Some(1000401), &doc["scenes"]["1000401"]).unwrap();
        assert!(scene.has_step_guides());
        assert_eq!(scene.guide_routes(0, false), Some(Vec::new()));
        assert_eq!(scene.guide_routes(1, false), Some(vec![25]));
        assert_eq!(scene.guide_routes(2, false), Some(vec![25]));
        assert_eq!(scene.guide_routes(3, false), Some(Vec::new()));
        assert_eq!(scene.guide_routes(4, false), Some(vec![33]));
        assert_eq!(scene.guide_routes(5, true), Some(Vec::new()));
    }

    #[test]
    fn cannons_and_patrol_spawns_parse_strictly() {
        assert_eq!(
            parse_cannon(&json!({"interaction":5300006,"fire":5353001,"why":"authored"})),
            Some(Cannon {
                interaction: 5300006,
                fire: 5353001,
            })
        );
        for invalid in [
            json!({"interaction":0,"fire":5353001}),
            json!({"interaction":5300006,"fire":0}),
            json!({"interaction":5300006,"fire":5353001,"unknown":true}),
            json!({"interaction":5300006}),
            json!({"interaction":2147483648i64,"fire":5353001}),
        ] {
            assert!(parse_cannon(&invalid).is_none(), "accepted {invalid}");
        }

        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let scene = parse_scene(Some(1000501), &doc["scenes"]["1000501"]).unwrap();
        let step = &scene.steps[1];
        assert_eq!(
            step.mechanics.cannon,
            Some(Cannon {
                interaction: 5300006,
                fire: 5353001,
            })
        );
        assert_eq!(step.fight[0].route, Some(97));
        assert_eq!(step.fight[1].route, Some(95));
        assert_eq!(step.fight[2].route, Some(96));
        assert_eq!(step.fight[1].point, 0);
    }

    #[test]
    fn rides_parse_strictly_and_validate_route_references() {
        assert_eq!(
            parse_ride(Some(&json!({
                "ride": 35,
                "alone": true,
                "speed": 150,
                "why": "authored"
            }))),
            Some(Some(Ride {
                route: 35,
                drive_to: 0,
                alone: true,
                speed_percent: 150,
            }))
        );
        assert_eq!(
            parse_ride(Some(&json!({"drive": 31, "speed": 150, "teleport": 31}))),
            Some(Some(Ride {
                route: 0,
                drive_to: 31,
                alone: false,
                speed_percent: 150,
            }))
        );
        assert_eq!(
            parse_ride(Some(&json!({"hold": 1000, "why": "delay"}))),
            Some(None)
        );
        for invalid in [
            json!({"ride": -1}),
            json!({"ride": 25.5}),
            json!({"ride": 25, "speed": 0}),
            json!({"ride": 25, "speed": 2147483648i64}),
            json!({"alone": true}),
            json!({"drive": 31, "alone": true}),
            json!({"ride": 25, "teleport": -1}),
            json!({"ride": 25, "hold": 60001}),
            json!({"ride": 25, "unknown": true}),
        ] {
            assert!(parse_ride(Some(&invalid)).is_none(), "accepted {invalid}");
        }
        let mut world = test_world();
        world.guide_routes.insert(35);
        let mechanics = parse_step_mechanics(&json!({
            "after": {"ride": 35, "alone": true, "speed": 150},
            "complete": [{"message": 11}]
        }))
        .unwrap();
        assert!(validate_step_mechanics(
            &[actor(10, 1, &[])],
            &mechanics,
            &world
        ));
        let missing = parse_step_mechanics(&json!({
            "after": {"ride": 99, "alone": true, "speed": 150},
            "complete": [{"message": 11}]
        }))
        .unwrap();
        assert!(!validate_step_mechanics(
            &[actor(10, 1, &[])],
            &missing,
            &world
        ));
    }

    #[test]
    fn embedded_shelter_parses_and_validates_its_catalog_references() {
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let scene = parse_scene(Some(3120702), &doc["scenes"]["3120702"]).unwrap();
        let step = &scene.steps[0];
        let shelter = step.mechanics.shelter.unwrap();
        assert_eq!(
            shelter,
            Shelter {
                boss: 5300010,
                cover: 5300011,
                tip: 4370002,
                skill: 5340301,
                every_ms: 20_000,
                warn_ms: 4_000,
                width: 1.5,
                depth: 6.0,
            }
        );
        assert!(ScriptedCatalog::load().get(3120702).is_some());
        let mut resolver = test_world();
        resolver.chats.insert(shelter.tip);
        resolver
            .skills
            .insert(i32::try_from(shelter.skill).unwrap());
        assert!(validate_shelter(
            &step.actors,
            &step.fight,
            &shelter,
            &resolver
        ));
        assert!(!validate_shelter(&[], &step.fight, &shelter, &resolver));
        assert!(!validate_shelter(&step.actors, &[], &shelter, &resolver));
        resolver.chats.remove(&shelter.tip);
        assert!(!validate_shelter(
            &step.actors,
            &step.fight,
            &shelter,
            &resolver
        ));
    }

    #[test]
    fn shelter_parse_rejects_unknown_fields_and_invalid_numbers() {
        let valid = serde_json::json!({
            "boss": 5300010, "cover": 5300011, "tip": 4370002, "skill": 5340301,
            "everyMs": 20000, "warnMs": 4000, "width": 1.5, "depth": 6, "why": "cover"
        });
        assert!(parse_shelter(&valid).is_some());
        for (key, value) in [
            ("boss", serde_json::json!(0)),
            ("cover", serde_json::json!(-1)),
            ("tip", serde_json::json!(1.5)),
            ("skill", serde_json::json!(0)),
            ("everyMs", serde_json::json!(4000)),
            ("warnMs", serde_json::json!(-1)),
            ("width", serde_json::json!(0.0)),
            ("depth", serde_json::json!(-6.0)),
            ("extra", serde_json::json!(1)),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            assert!(parse_shelter(&bad).is_none(), "accepted {key}");
        }
    }

    #[test]
    fn shelter_shadow_matches_upstream_geometry_and_fails_closed() {
        let shelter = Shelter {
            boss: 0,
            cover: 0,
            tip: 0,
            skill: 0,
            every_ms: 20_000,
            warn_ms: 4_000,
            width: 1.5,
            depth: 6.0,
        };
        for (x, z, expected) in [
            (0.0, 7.0, true),
            (1.4, 8.0, true),
            (2.0, 8.0, false),
            (0.0, 3.0, false),
            (0.0, 12.0, false),
        ] {
            assert_eq!(shelter.sheltered(0.0, 0.0, 0.0, 5.0, x, z), expected);
        }
        assert!(!shelter.sheltered(0.0, 0.0, 0.0, 0.4, 0.0, 1.0));
        assert!(!shelter.sheltered(f32::NAN, 0.0, 0.0, 5.0, 0.0, 7.0));
        let bad = Shelter {
            width: f32::INFINITY,
            ..shelter
        };
        assert!(!bad.sheltered(0.0, 0.0, 0.0, 5.0, 0.0, 7.0));
    }

    #[test]
    fn shelter_clock_warns_strikes_repeats_and_cleans_up() {
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let step = &parse_scene(Some(3120702), &doc["scenes"]["3120702"])
            .unwrap()
            .steps[0];
        let shelter = step.mechanics.shelter.unwrap();
        let mut resolver = test_world();
        resolver.chats.insert(shelter.tip);
        resolver
            .skills
            .insert(i32::try_from(shelter.skill).unwrap());
        let mut runtime = MechanicsRuntime::default();
        runtime
            .start_shelter(
                77,
                3120702,
                shelter,
                &step.actors,
                &step.fight,
                &resolver,
                1_000,
            )
            .unwrap();
        assert!(runtime.due_shelters(10_999).is_empty());
        assert!(runtime.take_due_shelter(77, 10_999).is_none());
        let warning = runtime.take_due_shelter(77, 11_000).unwrap();
        assert_eq!(warning.phase, ShelterPhase::Warn);
        assert_eq!(warning.due_at_ms, 11_000);
        assert!(runtime.take_due_shelter(77, 11_000).is_none());
        let strike = runtime.take_due_shelter(77, 15_000).unwrap();
        assert_eq!(strike.phase, ShelterPhase::Strike);
        assert_eq!(strike.due_at_ms, 15_000);
        assert_eq!(runtime.shelters[&77].due_at_ms, 31_000);
        // A delayed callback schedules from now, without replaying missed phases.
        let warning = runtime.take_due_shelter(77, 40_000).unwrap();
        assert_eq!(warning.phase, ShelterPhase::Warn);
        assert_eq!(runtime.shelters[&77].due_at_ms, 44_000);
        assert!(runtime
            .start_shelter(
                77,
                3120702,
                shelter,
                &step.actors,
                &step.fight,
                &resolver,
                50_000,
            )
            .is_some());
        assert_eq!(runtime.shelters[&77].due_at_ms, 44_000);
        runtime.clear_instance(77);
        assert!(runtime.due_shelters(u64::MAX).is_empty());
    }

    #[test]
    fn actor_steps_parse_while_unsupported_holds_fail_closed() {
        let scene = serde_json::json!({
            "name": "actor",
            "steps": [{"quest": 1, "stage": "actor", "actors": [{"npc": 1, "point": 2}],
                       "complete": [{"region": 3}]}]
        });
        assert_eq!(
            parse_actors(scene["steps"][0].get("actors")).unwrap().len(),
            1
        );
        assert!(parse_scene(Some(1), &scene).is_some());
        let scene = serde_json::json!({
            "name": "hold",
            "steps": [{"quest": 1, "stage": "wait", "after": {"hold": 60001},
                       "complete": [{"region": 3}]}]
        });
        assert!(parse_scene(Some(1), &scene).is_none());
        let scene = serde_json::json!({
            "name": "hold",
            "steps": [{"quest": 1, "stage": "wait", "after": {"hold": 13000},
                       "complete": [{"region": 3}]}]
        });
        assert_eq!(
            parse_scene(Some(2), &scene).unwrap().steps[0].hold_after_ms,
            13_000
        );
        let scene = serde_json::json!({
            "name": "ignored trigger",
            "steps": [{"quest": 1, "stage": "wait", "ignore": [{"region": 3}],
                       "complete": [{"region": 4}]}]
        });
        assert!(parse_scene(Some(3), &scene).is_none());
    }

    #[test]
    fn unknown_actor_type_fails_closed() {
        assert_eq!(ActorKind::from_npc_type(0), None);
        assert_eq!(ActorKind::from_npc_type(3), None);
        assert_eq!(ActorKind::from_npc_type(7), None);
        assert_eq!(ActorKind::from_npc_type(1).unwrap().entity_type(), 1);
        assert_eq!(ActorKind::from_npc_type(2).unwrap().entity_type(), 2);
        assert_eq!(ActorKind::from_npc_type(4).unwrap().entity_type(), 4);
        assert_eq!(ActorKind::from_npc_type(10).unwrap().entity_type(), 10);

        let world = test_world();
        let unknown_npc_type = actor(30, 1, &[]);
        assert!(validate_actor(&unknown_npc_type, &world).is_none());
        let missing_npc = actor(99, 1, &[]);
        assert!(validate_actor(&missing_npc, &world).is_none());

        // Unknown actor fields (including an explicit unknown type) fail closed.
        let unknown_field = serde_json::json!([
            {"npc": 10, "point": 1, "type": 7}
        ]);
        assert!(parse_actors(Some(&unknown_field)).is_none());
        let unknown_npc = serde_json::json!([
            {"npc": 0, "point": 1}
        ]);
        assert!(parse_actors(Some(&unknown_npc)).is_none());
    }

    #[test]
    fn duplicate_actor_id_fails_closed() {
        let duplicated = serde_json::json!([
            {"npc": 10, "point": 1, "buffs": [100]},
            {"npc": 10, "point": 1, "why": "same npc and point is the same actor id"}
        ]);
        assert!(parse_actors(Some(&duplicated)).is_none());

        let world = test_world();
        let actors = [actor(10, 1, &[]), actor(10, 1, &[100])];
        assert!(validate_actors(&actors, &world).is_none());

        // The same NPC at another point is a distinct actor.
        let distinct = serde_json::json!([
            {"npc": 10, "point": 1},
            {"npc": 10, "point": 2}
        ]);
        assert_eq!(parse_actors(Some(&distinct)).unwrap().len(), 2);
    }

    #[test]
    fn actor_specs_parse_and_validate_against_client_data() {
        let parsed = serde_json::json!([
            {"npc": 10, "point": 1, "buffs": [100, 200], "offset": [6, -1.5], "why": "monster"},
            {"npc": 20, "point": 2, "why": "npc"}
        ]);
        let actors = parse_actors(Some(&parsed)).unwrap();
        assert_eq!(actors[0].buffs, vec![100, 200]);
        assert_eq!(actors[0].offset, [6.0, -1.5]);
        assert!(!actors[0].companion);

        let world = test_world();
        let resolved = validate_actors(&actors, &world).unwrap();
        assert_eq!(resolved[0].kind, ActorKind::Monster);
        assert_eq!(resolved[1].kind, ActorKind::Npc);

        assert!(validate_actor(&actor(10, 1, &[999]), &world).is_none());
        assert!(validate_actor(&actor(10, 99, &[]), &world).is_none());
        let mut companion = actor(20, 2, &[]);
        companion.companion = true;
        assert!(validate_actor(&companion, &world).is_none());

        let bad_offset = serde_json::json!([
            {"npc": 10, "point": 1, "offset": [1]}
        ]);
        assert!(parse_actors(Some(&bad_offset)).is_none());
    }

    #[test]
    fn scene_actor_sync_creates_updates_and_destroys_with_stable_uids() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let first = actors
            .sync(&[actor(10, 1, &[100]), actor(20, 2, &[])], &world)
            .unwrap();
        assert_eq!(first.created.len(), 2);
        assert!(first.removed.is_empty());
        assert!(first.updated.is_empty());
        assert!(first
            .created
            .iter()
            .all(|actor| is_scene_actor_uid(actor.uid)));
        assert_eq!(first.created[0].kind, ActorKind::Monster);
        assert_eq!(first.created[1].kind, ActorKind::Npc);
        let kept_uid = first.created[0].uid;
        let removed_uid = first.created[1].uid;

        // Same (npc, point) stays with its UID; buffs change in place. The
        // absent NPC is destroyed and retired; a new spec gets a fresh UID.
        let second = actors
            .sync(&[actor(10, 1, &[100, 200]), actor(10, 3, &[])], &world)
            .unwrap();
        assert_eq!(second.created.len(), 1);
        assert_eq!(second.created[0].point(), 3);
        assert_ne!(second.created[0].uid, kept_uid);
        assert_eq!(second.removed.len(), 1);
        assert_eq!(second.removed[0].uid, removed_uid);
        assert_eq!(second.updated.len(), 1);
        assert_eq!(second.updated[0].uid, kept_uid);
        assert_eq!(second.updated[0].added, vec![200]);
        assert!(second.updated[0].removed.is_empty());
        assert_eq!(actors.active().len(), 2);
        assert!(actors.is_retired(removed_uid));
        assert!(!actors.is_retired(kept_uid));
        assert_eq!(actors.get(kept_uid).unwrap().buffs, vec![100, 200]);

        // A failed sync is atomic: the active set and UIDs are untouched.
        let snapshot: Vec<_> = actors.active().to_vec();
        assert!(actors.sync(&[actor(30, 1, &[])], &world).is_none());
        assert_eq!(actors.active(), snapshot.as_slice());

        let destroyed = actors.destroy_all();
        assert_eq!(destroyed.len(), 2);
        assert!(actors.active().is_empty());
        assert!(destroyed.iter().all(|actor| actors.is_retired(actor.uid)));
        assert!(
            actors.sync(&[actor(10, 1, &[])], &world).unwrap().created[0].uid
                > destroyed.iter().map(|actor| actor.uid).max().unwrap()
        );
    }

    struct TempGameData {
        root: std::path::PathBuf,
        data: GameData,
    }

    impl Drop for TempGameData {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn temp_game_data(files: &[(&str, Value)]) -> TempGameData {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("ro3-scripted-test-{}-{serial}", std::process::id()));
        std::fs::create_dir_all(root.join("config")).unwrap();
        for (name, value) in files {
            std::fs::write(
                root.join("config").join(name),
                serde_json::to_vec(value).unwrap(),
            )
            .unwrap();
        }
        let data = GameData::load(&root);
        TempGameData { root, data }
    }

    fn interaction_request(uid: u64, interaction: i32) -> NpcInteractionReq {
        NpcInteractionReq {
            npc_uid: uid as i64,
            interaction_id: interaction,
            pos: Some(Vec3 {
                x: 10.0,
                y: 1.0,
                z: 20.0,
            }),
            timestamp: 7,
            ..Default::default()
        }
    }

    #[test]
    fn runtime_sync_spawns_destroys_keeps_uids_and_updates_buffs() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;

        let mut moved = actor(10, 1, &[100]);
        moved.offset = [3.0, -2.0];
        let first = actors
            .sync_runtime(
                &[moved, actor(20, 2, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        assert_eq!(first.created.len(), 2);
        assert_eq!(fake.events.len(), 2);
        assert_eq!(
            fake.events[0],
            FakeEvent::Spawn {
                uid: first.created[0].uid,
                kind: ActorKind::Monster,
                pos: [13.0, 1.0, 18.0],
                buffs: vec![100],
            }
        );
        assert_eq!(
            fake.events[1],
            FakeEvent::Spawn {
                uid: first.created[1].uid,
                kind: ActorKind::Npc,
                pos: [-5.0, 2.0, 7.0],
                buffs: vec![],
            }
        );
        let kept_uid = first.created[0].uid;
        let removed_uid = first.created[1].uid;
        let kept_buff_guid = actors.buffs(kept_uid).unwrap()[0].guid;
        assert_eq!(actors.placement(kept_uid).unwrap().pos, [13.0, 1.0, 18.0]);
        assert_eq!(actors.placement(kept_uid).unwrap().face, 90.0);
        assert!(fake.aoi.contains(&aoi::Entity::Monster(kept_uid as i64)));
        assert!(fake.aoi.contains(&aoi::Entity::Npc(removed_uid as i64)));

        fake.events.clear();
        let second = actors
            .sync_runtime(
                &[actor(10, 1, &[100, 200]), actor(10, 3, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                2_000,
            )
            .unwrap();
        assert_eq!(second.created.len(), 1);
        assert_eq!(second.created[0].point(), 3);
        assert_ne!(second.created[0].uid, kept_uid);
        assert_ne!(second.created[0].uid, removed_uid);
        assert_eq!(second.removed[0].uid, removed_uid);
        assert_eq!(second.updated[0].uid, kept_uid);
        assert_eq!(second.updated[0].added, vec![200]);
        assert!(actors.is_retired(removed_uid));
        assert!(!actors.is_retired(kept_uid));
        assert_eq!(
            fake.events,
            vec![
                FakeEvent::Destroy {
                    uid: removed_uid,
                    pos: [-5.0, 2.0, 7.0],
                },
                FakeEvent::Spawn {
                    uid: second.created[0].uid,
                    kind: ActorKind::Monster,
                    pos: [30.0, 3.0, 40.0],
                    buffs: vec![],
                },
                FakeEvent::Buffs {
                    uid: kept_uid,
                    buffs: vec![100, 200],
                    added: vec![200],
                    removed_guids: vec![],
                },
            ]
        );
        let kept_buffs = actors.buffs(kept_uid).unwrap();
        assert_eq!(
            kept_buffs
                .iter()
                .map(|buff| buff.config_id)
                .collect::<Vec<_>>(),
            vec![100, 200]
        );
        assert_eq!(kept_buffs[0].guid, kept_buff_guid);
        let added_guid = kept_buffs[1].guid;

        // Removing a buff reports its old GUID and keeps remaining buffs stable.
        fake.events.clear();
        actors
            .sync_runtime(
                &[actor(10, 1, &[200])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                3_000,
            )
            .unwrap();
        assert_eq!(
            fake.events,
            vec![
                FakeEvent::Destroy {
                    uid: second.created[0].uid,
                    pos: [30.0, 3.0, 40.0],
                },
                FakeEvent::Buffs {
                    uid: kept_uid,
                    buffs: vec![200],
                    added: vec![],
                    removed_guids: vec![kept_buff_guid],
                },
            ]
        );
        assert_eq!(actors.buffs(kept_uid).unwrap()[0].guid, added_guid);
    }

    #[test]
    fn runtime_sync_failure_is_atomic_and_emits_no_effects() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;
        let first = actors
            .sync_runtime(
                &[actor(10, 1, &[100])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        let uid = first.created[0].uid;
        let active_before = actors.active().to_vec();
        let buffs_before = actors.buffs(uid).unwrap().to_vec();
        let placement_before = actors.placement(uid);
        let events_before = fake.events.len();
        let serial_before = serial;

        // Invalid actor type in the wanted list rejects the whole sync.
        assert!(actors
            .sync_runtime(
                &[actor(10, 1, &[200]), actor(30, 2, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                2_000,
            )
            .is_none());
        assert_eq!(actors.active(), active_before.as_slice());
        assert_eq!(actors.get(uid).unwrap().buffs, vec![100]);
        assert_eq!(actors.buffs(uid).unwrap(), buffs_before.as_slice());
        assert_eq!(actors.placement(uid), placement_before);
        assert_eq!(fake.events.len(), events_before);
        assert_eq!(serial, serial_before);
        assert!(!actors.is_retired(uid));

        // A point known to validation but without placement also fails before
        // any active/buff/serial/world mutation.
        assert!(actors
            .sync_runtime(
                &[actor(10, 1, &[100]), actor(10, 4, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                2_000,
            )
            .is_none());
        assert_eq!(actors.active(), active_before.as_slice());
        assert_eq!(actors.buffs(uid).unwrap(), buffs_before.as_slice());
        assert_eq!(fake.events.len(), events_before);
        assert_eq!(serial, serial_before);
    }

    #[test]
    fn runtime_destroy_retires_every_actor_and_emits_leave() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;
        let first = actors
            .sync_runtime(
                &[actor(10, 1, &[100]), actor(20, 2, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        let uids: Vec<u64> = first.created.iter().map(|actor| actor.uid).collect();
        fake.events.clear();
        let removed = actors.destroy_runtime(&world, &mut fake, 77, 5);
        assert_eq!(removed.len(), 2);
        assert!(actors.active().is_empty());
        assert!(actors.placement(uids[0]).is_none());
        assert!(fake.aoi.is_empty());
        assert!(uids.iter().all(|uid| actors.is_retired(*uid)));
        assert_eq!(fake.events.len(), 2);
        assert!(fake
            .events
            .iter()
            .all(|event| matches!(event, FakeEvent::Destroy { .. })));
    }

    #[test]
    fn retired_actor_interaction_echoes_success_and_counts_for_nothing() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;
        let first = actors
            .sync_runtime(
                &[actor(10, 1, &[100]), actor(20, 2, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        let active_uid = first.created[0].uid;
        let removed_uid = first.created[1].uid;
        actors.sync(&[actor(10, 1, &[100])], &world).unwrap();
        assert!(actors.is_retired(removed_uid));

        let retained = interaction_request(active_uid, 42);
        assert!(matches!(
            actors.classify_interaction_uid(retained.npc_uid),
            Some(ActorInteractionTarget::Active(_))
        ));
        let missing_uid = SCENE_ACTOR_UID_BASE | 9999;
        assert_eq!(
            actors.classify_interaction_uid(missing_uid as i64),
            Some(ActorInteractionTarget::Missing)
        );
        assert!(actors.classify_interaction_uid(123).is_none());

        let request = interaction_request(removed_uid, 42);
        assert_eq!(
            actors.classify_interaction_uid(request.npc_uid),
            Some(ActorInteractionTarget::Retired)
        );
        let response = retired_interaction_response(&request);
        assert_eq!(response.result, 0);
        assert_eq!(response.req, Some(request));

        let temp = temp_game_data(&[]);
        let retired = actors
            .handle_interaction(&request, &temp.data, 2_000)
            .unwrap();
        assert_eq!(retired.response.result, 0);
        assert_eq!(retired.response.req, Some(request));
        assert!(retired.active.is_none());
        assert!(retired.message.is_none());
        let missing = actors
            .handle_interaction(&interaction_request(missing_uid, 42), &temp.data, 2_000)
            .unwrap();
        assert_eq!(missing.response.result, crate::npc::ERROR_NPC_MISSING);
        assert!(retired.message.is_none());
    }

    #[test]
    fn active_actor_interaction_validates_skill_and_buff_gate() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;
        let first = actors
            .sync_runtime(
                &[actor(10, 1, &[100])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        let uid = first.created[0].uid;
        let temp = temp_game_data(&[
            (
                "NPCConfig.json",
                serde_json::json!({
                    "10": {"_iID": 10, "_iNPCType": 1, "_kName": [1], "_iCamp": 1,
                           "_iInteractID": [42, 43]}
                }),
            ),
            (
                "BuffConfig.json",
                serde_json::json!({
                    "100": {"_iID": 100, "_iBuffID": 53014, "_iTime": 10000}
                }),
            ),
            (
                "LC_ConditionList.json",
                serde_json::json!({
                    "7": {"_iID": 7, "m_kSubConditionList": [{"m_kData": [1004, 53014]}]}
                }),
            ),
            (
                "NPCInteractConfig.json",
                serde_json::json!({
                    "42": {"_iID": 42, "_iNPCCondition": 7,
                           "_kEXECAction": [["210", "5300028"]]},
                    "43": {"_iID": 43, "_iNPCCondition": 0, "_kEXECAction": []}
                }),
            ),
        ]);
        let allowed = actors
            .handle_interaction(&interaction_request(uid, 42), &temp.data, 2_000)
            .unwrap();
        assert_eq!(allowed.response.result, 0);
        assert_eq!(allowed.message, Some(5300028));
        assert_eq!(allowed.active.unwrap().uid, uid);

        let no_message = actors
            .handle_interaction(&interaction_request(uid, 43), &temp.data, 2_000)
            .unwrap();
        assert_eq!(no_message.response.result, 0);
        assert_eq!(no_message.message, None);

        let wrong = actors
            .handle_interaction(&interaction_request(uid, 44), &temp.data, 2_000)
            .unwrap();
        assert_eq!(wrong.response.result, crate::npc::ERROR_NPC_PARAMETER);

        // Removing the gating buff closes the interaction.
        actors
            .sync_runtime(
                &[actor(10, 1, &[])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                3_000,
            )
            .unwrap();
        let gated = actors
            .handle_interaction(&interaction_request(uid, 42), &temp.data, 3_000)
            .unwrap();
        assert_eq!(gated.response.result, crate::npc::ERROR_NPC_PARAMETER);
        assert_eq!(gated.message, None);
        let non_actor = NpcInteractionReq {
            npc_uid: 123,
            ..interaction_request(uid, 42)
        };
        assert!(actors
            .handle_interaction(&non_actor, &temp.data, 3_000)
            .is_none());
    }

    #[test]
    fn actor_snapshots_and_aoi_enter_leave_use_actor_state() {
        let world = test_world();
        let mut actors = SceneActors::new();
        let mut fake = FakeWorld::default();
        let mut serial = 900_000;
        let first = actors
            .sync_runtime(
                &[actor(10, 1, &[100])],
                &world,
                &mut fake,
                77,
                5,
                &mut serial,
                1_000,
            )
            .unwrap();
        let owned = first.created[0].clone();
        let profile = ActorEntityProfile {
            name: "Actor".into(),
            camp: 2,
            element_type: 3,
            level: 12,
            max_hp: 500,
            hp: 500,
            max_sp: 100,
            speed_cm: 150,
        };
        let snapshot = actors.entity_snapshot(&owned, &profile, 1_500).unwrap();
        assert_eq!(snapshot.uuid, owned.uid);
        assert_eq!(snapshot.entity_type, 1);
        assert_eq!(snapshot.entity_template_id, 10);
        assert_eq!(snapshot.entity_camp, 2);
        assert_eq!(snapshot.element_type, 3);
        let movement = snapshot.movement_info.as_ref().unwrap();
        let pos = movement.pos.as_ref().unwrap();
        assert_eq!((pos.x, pos.y, pos.z), (10.0, 1.0, 20.0));
        assert_eq!(snapshot.property.len(), 6);
        assert_eq!(
            snapshot.property[0],
            AoIProperty {
                idx: 101,
                data: 500,
                base_data: 500,
            }
        );
        let buffs = snapshot.buff_data.as_ref().unwrap();
        assert_eq!(buffs.add_buffs.len(), 1);
        assert_eq!(buffs.add_buffs[0].config_id, 100);
        assert_eq!(buffs.add_buffs[0].expire_time, 0);
        assert_eq!(buffs.add_buffs[0].duration, 0);
        assert_eq!(buffs.add_buffs[0].source_id, owned.uid as i64);
        let later = actors.entity_snapshot(&owned, &profile, 61_000).unwrap();
        assert_eq!(
            later.buff_data.as_ref().unwrap().add_buffs.len(),
            1,
            "actor-bound buffs do not expire on the ordinary 60 second fallback"
        );

        let npc = SceneActorInstance {
            uid: SCENE_ACTOR_UID_BASE | 3,
            id: ActorId { npc: 20, point: 2 },
            kind: ActorKind::Npc,
            buffs: vec![100],
            offset: [0.0, 0.0],
        };
        let npc_placement = ActorPlacement {
            pos: [100.0, 5.0, 6.0],
            face: 45.0,
        };
        let npc_profile = ActorEntityProfile {
            name: "Guide".into(),
            camp: 1,
            element_type: 0,
            level: 1,
            max_hp: 0,
            hp: 0,
            max_sp: 0,
            speed_cm: 0,
        };
        let npc_entity = actor_entity_snapshot(
            &npc,
            npc_placement,
            &npc_profile,
            &[ActorBuff {
                guid: 1,
                config_id: 100,
                expire_ms: 9_000,
                duration_ms: 10_000,
                pile: 1,
                source_id: 0,
            }
            .wire()],
            1_000,
            1_500,
        );
        assert_eq!(npc_entity.uuid, npc.uid);
        assert_eq!(npc_entity.entity_type, 2);
        assert_eq!(npc_entity.name, "Guide");
        assert_eq!(
            npc_entity
                .movement_info
                .as_ref()
                .unwrap()
                .pos
                .as_ref()
                .unwrap()
                .x,
            100.0
        );
        assert_eq!(
            npc_entity.buff_data.as_ref().unwrap().add_buffs[0].config_id,
            100
        );

        // AOI selection reuses the shared view/leave rules and produces 31037 payloads.
        let near = SceneActorInstance {
            uid: SCENE_ACTOR_UID_BASE | 4,
            id: ActorId { npc: 20, point: 2 },
            kind: ActorKind::Npc,
            buffs: vec![],
            offset: [0.0, 0.0],
        };
        let near_placement = ActorPlacement {
            pos: [10.0, 0.0, 0.0],
            face: 0.0,
        };
        let selection = select_actor_aoi(
            &HashSet::new(),
            &[(&near, near_placement), (&npc, npc_placement)],
            [0.0, 0.0, 0.0],
            false,
        );
        assert_eq!(
            selection.visible,
            HashSet::from([aoi::Entity::Npc(near.uid as i64)])
        );
        assert_eq!(selection.entered, vec![aoi::Entity::Npc(near.uid as i64)]);
        let leave = select_actor_aoi(
            &{
                let mut previous = HashSet::new();
                previous.insert(aoi::Entity::Npc(near.uid as i64));
                previous
            },
            &[(
                &near,
                ActorPlacement {
                    pos: [70.0, 0.0, 0.0],
                    face: 0.0,
                },
            )],
            [0.0, 0.0, 0.0],
            false,
        );
        assert_eq!(leave.left, vec![aoi::Entity::Npc(near.uid as i64)]);
        let enter_data = actor_aoi_enter_data(vec![npc_entity], false);
        assert_eq!(enter_data.bases.len(), 1);
        assert_eq!(
            actor_aoi_leave_data(vec![near.uid]).leave_aoi,
            vec![near.uid]
        );
        assert_eq!(
            actor_for_aoi_entity(&actors, actor_aoi_entity(&owned))
                .unwrap()
                .uid,
            owned.uid
        );
    }

    fn map_point(x: f32, z: f32) -> MapPoint {
        MapPoint {
            x,
            y: 0.0,
            z,
            face: 0.0,
        }
    }

    fn shuffle_fixture() -> (Vec<SceneActor>, Shuffle, TestWorld) {
        let actors = vec![
            actor(400138, 1, &[]),
            actor(400138, 2, &[]),
            actor(400134, 1, &[]),
        ];
        let shuffle = Shuffle {
            bell: 400138,
            hidden: 2,
            swaps: vec![(1, 2)],
            lanes: HashMap::from([(1, 4), (2, 5)]),
            speed_cm: 1000,
            after: vec![400134],
            say: 500,
            ring: 400134,
            cat_npc: 0,
            cat_from: 0,
        };
        let world = TestWorld {
            npcs: HashMap::from([
                (400131, 2),
                (400133, 1),
                (400134, 1),
                (400138, 1),
                (400140, 3),
            ]),
            points: HashSet::from([1, 2, 3, 4, 5, 25, 26, 27, 29, 30, 31, 33, 34, 35]),
            point_pos: HashMap::from([
                (1, map_point(0.0, 0.0)),
                (2, map_point(20.0, 0.0)),
                (3, map_point(20.0, 40.0)),
                (4, map_point(-10.0, 0.0)),
                (5, map_point(30.0, 0.0)),
            ]),
            buffs: HashSet::from([100, 200, 300]),
            chats: HashSet::from([500, 5310002]),
            skills: HashSet::from([600]),
            speeds: HashMap::from([(400133, 500)]),
            guide_routes: HashSet::new(),
        };
        (actors, shuffle, world)
    }

    fn shell_game_resolver() -> TestWorld {
        let points = [25, 26, 27, 29, 30, 31, 33, 34, 35];
        TestWorld {
            npcs: HashMap::from([
                (400131, 2),
                (400132, 2),
                (400133, 2),
                (400134, 2),
                (400135, 2),
                (400136, 2),
                (400138, 1),
            ]),
            points: points.into_iter().collect(),
            point_pos: points
                .iter()
                .enumerate()
                .map(|(index, point)| (*point, map_point(index as f32 * 10.0, 0.0)))
                .collect(),
            buffs: HashSet::from([5402101, 5402201]),
            chats: HashSet::from([5310002, 5310003, 5310004, 5310008, 5310009]),
            skills: HashSet::new(),
            speeds: HashMap::from([(400133, 500)]),
            guide_routes: HashSet::new(),
        }
    }

    #[test]
    fn embedded_slide_shuffle_delay_ignore_and_reaction_parse() {
        let catalog = ScriptedCatalog::load();
        assert!(catalog.get(1000201).is_some());
        assert!(catalog.get(3120402).is_some());
        assert!(catalog.get(3120703).is_some());
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let slide_step = &doc["scenes"]["1000201"]["steps"][2];
        let mechanics = parse_step_mechanics(slide_step).unwrap();
        assert_eq!(
            mechanics.slide,
            Some(Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 5362001,
                camera: 14,
                buff: 5363201,
            })
        );
        assert!(mechanics.shuffle.is_none());
        assert!(parse_scene(Some(1000201), &doc["scenes"]["1000201"]).is_some());
        let culvert = parse_scene(Some(1000201), &doc["scenes"]["1000201"]).unwrap();
        assert_eq!(
            match_scripted_interaction(&culvert.steps[1], 5300030),
            Some(0)
        );
        assert_eq!(
            parse_scene_clear_policy(&doc["scenes"]["1000201"])
                .unwrap()
                .continue_after_ms,
            1_000
        );

        let round1 = parse_step_mechanics(&doc["scenes"]["3120703"]["steps"][0]).unwrap();
        let shuffle = round1.shuffle.as_ref().unwrap();
        assert_eq!(
            (shuffle.bell, shuffle.hidden, shuffle.ends()),
            (400138, 31, 31)
        );
        assert_eq!(shuffle.swaps, vec![(31, 29), (29, 30), (30, 31)]);
        assert_eq!(shuffle.lanes.get(&29), Some(&35));
        assert_eq!(shuffle.lanes.get(&30), Some(&34));
        assert_eq!(shuffle.lanes.get(&31), Some(&33));
        assert_eq!(
            (shuffle.speed_cm, shuffle.say, shuffle.ring),
            (1500, 5310002, 400134)
        );
        assert_eq!((shuffle.cat_npc, shuffle.cat_from), (400133, 27));
        assert_eq!(shuffle.after, vec![400134, 400135, 400136]);
        assert_eq!(round1.reaction.as_ref().unwrap().speaker, 400131);
        assert_eq!(
            round1.reaction.as_ref().unwrap().ignored,
            ReactionEffect {
                say: 5310004,
                buff: 5402201,
                on: 400138,
            }
        );

        let round2 = parse_step_mechanics(&doc["scenes"]["3120703"]["steps"][1]).unwrap();
        let shuffle = round2.shuffle.as_ref().unwrap();
        assert_eq!(
            (shuffle.hidden, shuffle.ends(), shuffle.cat_npc),
            (31, 29, 0)
        );
        assert_eq!(
            (shuffle.cat_from, shuffle.swaps.clone()),
            (0, vec![(31, 30), (30, 29)])
        );
        assert!(round2.reaction.as_ref().unwrap().start.is_empty());
        let scene = parse_scene(Some(3120703), &doc["scenes"]["3120703"]).unwrap();
        assert!(scene.leaves_after_clear());
        assert_eq!(scene.steps[0].ignore[0].id, 12);
        assert_eq!(scene.steps[1].ignore[0].id, 12);
    }

    #[test]
    fn slide_parse_rejects_unknown_and_boundary_values() {
        let parsed = parse_slide(&serde_json::json!({
            "side": 800, "down": 3000, "endSkill": 600, "camera": 14, "buff": 100, "why": "ok"
        }))
        .unwrap();
        assert_eq!(
            parsed,
            Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 600,
                camera: 14,
                buff: 100,
            }
        );
        assert_eq!(
            parse_slide(&serde_json::json!({"side": 1, "down": 2})).unwrap(),
            Slide {
                side_cm: 1,
                down_cm: 2,
                end_skill: 0,
                camera: 0,
                buff: 0,
            }
        );
        // i32 boundaries parse (upstream GetInt32 imposes no positivity rule).
        assert_eq!(
            parse_slide(&serde_json::json!({"side": i32::MIN, "down": i32::MAX}))
                .unwrap()
                .side_cm,
            i32::MIN
        );
        for bad in [
            serde_json::json!({"side": 1}),
            serde_json::json!({"down": 2}),
            serde_json::json!({"side": 1, "down": 2, "extra": 3}),
            serde_json::json!({"side": 1, "down": 2, "endSkill": i64::from(i32::MAX) + 1}),
            serde_json::json!({"side": 1, "down": 2, "camera": 1.5}),
            serde_json::json!({"side": "1", "down": 2}),
            serde_json::json!({"side": 1, "down": 2, "buff": null}),
            serde_json::json!({"side": 1, "down": 2, "why": 3}),
            serde_json::json!([]),
        ] {
            assert!(parse_slide(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn shuffle_parse_rejects_unknown_and_boundary_values() {
        let parsed = parse_shuffle(&serde_json::json!({
            "bell": 400138, "hidden": 31,
            "swaps": [[31, 29], [29, 30]],
            "lanes": {"29": 35, "30": 34, "31": 33},
            "speed": 1500, "after": [400134, 400135], "say": 5310002, "ring": 400134,
            "cat": {"npc": 400133, "from": 27}, "why": "ok"
        }))
        .unwrap();
        assert_eq!(parsed.bell, 400138);
        assert_eq!(parsed.hidden, 31);
        assert_eq!(parsed.swaps, vec![(31, 29), (29, 30)]);
        assert_eq!(parsed.lanes.len(), 3);
        assert_eq!(parsed.speed_cm, 1500);
        assert_eq!(parsed.after, vec![400134, 400135]);
        assert_eq!((parsed.say, parsed.ring), (5310002, 400134));
        assert_eq!((parsed.cat_npc, parsed.cat_from), (400133, 27));

        let no_cat = parse_shuffle(&serde_json::json!({
            "bell": 1, "hidden": 2, "swaps": [], "lanes": {},
            "speed": 0, "after": [], "say": 0, "ring": 0
        }))
        .unwrap();
        assert_eq!((no_cat.cat_npc, no_cat.cat_from), (0, 0));
        assert_eq!(no_cat.ends(), 2);

        let extremes = parse_shuffle(&serde_json::json!({
            "bell": i32::MAX, "hidden": i64::MIN, "swaps": [[i64::MAX, i64::MIN]],
            "lanes": {"9223372036854775807": -9223372036854775808i64},
            "speed": i32::MIN, "after": [i32::MIN], "say": i32::MAX, "ring": i32::MIN
        }))
        .unwrap();
        assert_eq!(extremes.hidden, i64::MIN);
        assert_eq!(extremes.ends(), i64::MAX);

        for bad in [
            serde_json::json!({"hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2, 3]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {"x": 3}, "speed": 1, "after": [], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {"1": "3"}, "speed": 1, "after": [], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": ["x"], "say": 1, "ring": 1}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1, "cat": {"npc": 1}}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1, "cat": {"from": 1}}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1, "cat": {"npc": 1, "from": 2, "extra": 3}}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1, "extra": 3}),
            serde_json::json!({"bell": 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1, "why": 7}),
            serde_json::json!({"bell": i64::from(i32::MAX) + 1, "hidden": 2, "swaps": [[1, 2]], "lanes": {}, "speed": 1, "after": [], "say": 1, "ring": 1}),
        ] {
            assert!(parse_shuffle(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn slide_validation_rejects_unknown_config_and_checks_boundaries() {
        let world = test_world();
        assert!(validate_slide(
            &Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 600,
                camera: 14,
                buff: 100,
            },
            &world
        ));
        assert!(validate_slide(
            &Slide {
                side_cm: 0,
                down_cm: 0,
                end_skill: 0,
                camera: 0,
                buff: 0,
            },
            &world
        ));
        // Upstream constrains neither speed value nor camera to a server row.
        assert!(validate_slide(
            &Slide {
                side_cm: -1,
                down_cm: 0,
                end_skill: 0,
                camera: -5,
                buff: 0,
            },
            &world
        ));
        for bad in [
            Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 601,
                camera: 0,
                buff: 0,
            },
            Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 0,
                camera: 0,
                buff: 999,
            },
            Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: -1,
                camera: 0,
                buff: 0,
            },
            Slide {
                side_cm: 800,
                down_cm: 3000,
                end_skill: 0,
                camera: 0,
                buff: -1,
            },
        ] {
            assert!(!validate_slide(&bad, &world));
        }
    }

    #[test]
    fn shuffle_validation_matches_upstream_rules() {
        let (actors, shuffle, world) = shuffle_fixture();
        assert!(validate_shuffle(&actors, &shuffle, &world));
        assert_eq!(shuffle.ends(), 1);

        let mut bad = shuffle.clone();
        bad.speed_cm = 0;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.speed_cm = -1;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.swaps.clear();
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.swaps = vec![(1, 1)];
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.swaps = vec![(1, 99)];
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.hidden = 99;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.lanes.remove(&2);
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.lanes.insert(2, 999);
        assert!(!validate_shuffle(&actors, &bad, &world));
        // Extra lanes are not rejected by upstream ShuffleResolves.
        let mut extra_lane = shuffle.clone();
        extra_lane.lanes.insert(99, 4);
        assert!(validate_shuffle(&actors, &extra_lane, &world));

        let mut bad = shuffle.clone();
        bad.cat_npc = 400133;
        bad.cat_from = 999;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.cat_npc = 999;
        bad.cat_from = 3;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.cat_npc = 400140;
        bad.cat_from = 3;
        assert!(!validate_shuffle(&actors, &bad, &world));
        // cat_npc 0 makes the CatFrom check short-circuit, as upstream.
        let mut zero_cat = shuffle.clone();
        zero_cat.cat_npc = 0;
        zero_cat.cat_from = 999;
        assert!(validate_shuffle(&actors, &zero_cat, &world));

        let mut bad = shuffle.clone();
        bad.say = 501;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.after = vec![400135];
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut bad = shuffle.clone();
        bad.ring = 400131;
        let mut actors_with_other = actors.clone();
        actors_with_other.push(actor(400131, 1, &[]));
        bad.after = vec![400134];
        assert!(!validate_shuffle(&actors_with_other, &bad, &world));
        let mut bad = shuffle.clone();
        bad.ring = 400135;
        assert!(!validate_shuffle(&actors, &bad, &world));
        let mut ring_mismatch = actors.clone();
        ring_mismatch[2].point = 2;
        assert!(!validate_shuffle(&ring_mismatch, &shuffle, &world));

        let mechanics = StepMechanics {
            guides: None,
            cannon: None,
            ride: None,
            slide: Some(Slide {
                side_cm: 1,
                down_cm: 2,
                end_skill: 600,
                camera: 0,
                buff: 100,
            }),
            shuffle: Some(shuffle),
            reaction: None,
            shelter: None,
            seek: None,
            clear_policy: SceneClearPolicy::default(),
        };
        assert!(validate_step_mechanics(&actors, &mechanics, &world));
        let bad_mechanics = StepMechanics {
            guides: None,
            cannon: None,
            ride: None,
            slide: Some(Slide {
                side_cm: 1,
                down_cm: 2,
                end_skill: 601,
                camera: 0,
                buff: 0,
            }),
            shuffle: mechanics.shuffle.clone(),
            reaction: None,
            shelter: None,
            seek: None,
            clear_policy: SceneClearPolicy::default(),
        };
        assert!(!validate_step_mechanics(&actors, &bad_mechanics, &world));

        // The embedded reconstruction's two rounds resolve against the data it names.
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        for step in doc["scenes"]["3120703"]["steps"].as_array().unwrap() {
            let actors = parse_actors(step.get("actors")).unwrap();
            let shuffle = parse_step_mechanics(step).unwrap().shuffle.unwrap();
            assert!(validate_shuffle(&actors, &shuffle, &world));
        }
    }

    #[test]
    fn slide_runtime_transitions_commands_are_atomic_and_idempotent() {
        let world = test_world();
        let slide = Slide {
            side_cm: 800,
            down_cm: 3000,
            end_skill: 600,
            camera: 14,
            buff: 100,
        };
        let mut runtime = SlideRuntime::new();
        assert!(!runtime.is_sliding());
        let start = runtime.start(&slide, &world, 7).unwrap();
        assert!(runtime.is_sliding());
        assert_eq!(runtime.state, Some(1));
        assert_eq!(runtime.speed, Some([800, 3000]));
        assert_eq!(runtime.camera, Some(14));
        assert_eq!(start.custom_datas.len(), 3);
        let speed = start.custom_datas[0].custom_param.as_ref().unwrap();
        assert_eq!(start.custom_datas[0].id, SLIDE_SPEED_DATA);
        assert_eq!(speed.tp, custom_param::ParamType::ListLong as i32);
        assert_eq!(speed.list_long_param, vec![800, 3000]);
        let camera = start.custom_datas[1].custom_param.as_ref().unwrap();
        assert_eq!(start.custom_datas[1].id, SLIDE_CAMERA_DATA);
        assert_eq!(camera.long_param, 14);
        let state = start.custom_datas[2].custom_param.as_ref().unwrap();
        assert_eq!(start.custom_datas[2].id, SLIDE_STATE_DATA);
        assert_eq!(state.long_param, 1);
        assert_eq!(
            start.buff,
            Some(SlideBuff {
                config_id: 100,
                duration_ms: SLIDE_BUFF_MS,
                source_id: 7,
            })
        );

        // A repeated start is the same ordered command set and keeps the state.
        assert_eq!(runtime.start(&slide, &world, 7).unwrap(), start);

        let no_camera = Slide {
            side_cm: 100,
            down_cm: 200,
            end_skill: 0,
            camera: 0,
            buff: 0,
        };
        assert_eq!(
            runtime
                .start(&no_camera, &world, 7)
                .unwrap()
                .custom_datas
                .len(),
            2
        );
        assert_eq!(runtime.camera, Some(14)); // camera 0 does not clear a stored one
        assert_eq!(runtime.speed, Some([100, 200]));
        let snapshot = runtime.clone();
        let bad = Slide {
            end_skill: 999,
            ..slide
        };
        assert!(runtime.start(&bad, &world, 7).is_none());
        assert_eq!(runtime, snapshot);

        let stop = runtime.stop().unwrap();
        assert_eq!(stop.id, SLIDE_STATE_DATA);
        assert_eq!(stop.custom_param.unwrap().long_param, 0);
        assert!(!runtime.is_sliding());
        assert_eq!(runtime.state, None);
        assert_eq!(runtime.speed, None);
        assert_eq!(runtime.camera, None);
        assert!(runtime.stop().is_none());
        assert_eq!(runtime, SlideRuntime::default());

        // The end animation only goes out once, for a still-sliding player.
        runtime.start(&slide, &world, 7).unwrap();
        let end = runtime.end(&slide).unwrap();
        assert_eq!(end.custom_data.custom_param.unwrap().long_param, 0);
        assert_eq!(end.end_skill, Some(600));
        assert!(runtime.end(&slide).is_none());

        let wrong = Slide {
            end_skill: 0,
            ..slide
        };
        runtime.start(&wrong, &world, 7).unwrap();
        assert_eq!(runtime.end(&wrong).unwrap().end_skill, None);
        let fresh = SlideRuntime::default();
        assert!(fresh.clone().start(&bad, &world, 7).is_none());
        assert_eq!(fresh, SlideRuntime::default());

        let change = slide_custom_data_change(42, slide_state_custom_data(1));
        assert_eq!(change.entity_id, 42);
        assert_eq!(change.custom_datas.len(), 1);
        assert_eq!(change.custom_datas[0].id, SLIDE_STATE_DATA);
    }

    #[test]
    fn slide_end_animation_and_leg_sampling_helpers() {
        let temp = temp_game_data(&[(
            "SkillConfig.json",
            serde_json::json!({
                "600": {"_iID": 600, "_iActionTime": 2067}
            }),
        )]);
        let info =
            slide_end_skill_info(&temp.data, 600, 42, [1.0, 2.0, 3.0], 90.0, 77, 999).unwrap();
        assert_eq!(
            (
                info.src_id,
                info.skill_id,
                info.target_id,
                info.skill_ms,
                info.play_act,
                info.session_id,
                info.start_time
            ),
            (42, 600, 42, 2067, true, 77, 999)
        );
        assert_eq!(info.face, 90.0);
        let pos = info.target_pos.unwrap();
        assert_eq!((pos.x, pos.y, pos.z), (1.0, 2.0, 3.0));
        assert!(slide_end_skill_info(&temp.data, 0, 42, [0.0; 3], 0.0, 1, 1).is_none());
        assert!(slide_end_skill_info(&temp.data, 999, 42, [0.0; 3], 0.0, 1, 1).is_none());

        let mut calls = 0;
        assert!(!slide_leg_reached(
            [0.0, 0.0],
            [10.0, 0.0],
            false,
            false,
            |_, _| {
                calls += 1;
                false
            }
        ));
        assert_eq!(calls, 1); // endpoint tested, leg not sampled for a walker
        calls = 0;
        assert!(!slide_leg_reached(
            [0.0, 0.0],
            [10.0, 0.0],
            true,
            false,
            |_, _| {
                calls += 1;
                false
            }
        ));
        assert_eq!(calls, 10); // endpoint + ceil(10 m) - 1 intermediate samples
        assert!(slide_leg_reached(
            [0.0, 0.0],
            [10.0, 0.0],
            true,
            false,
            |x, z| (x - 5.0).abs() < 0.001 && z.abs() < 0.001
        ));
        assert!(slide_leg_reached(
            [0.0, 0.0],
            [10.0, 0.0],
            false,
            true,
            |x, _| x > 4.9
        ));
        assert!(slide_leg_reached(
            [0.0, 0.0],
            [10.0, 0.0],
            false,
            false,
            |x, _| x == 10.0
        ));
        calls = 0;
        assert!(!slide_leg_reached(
            [0.0, 0.0],
            [250.0, 0.0],
            true,
            false,
            |_, _| {
                calls += 1;
                false
            }
        ));
        assert_eq!(calls, SLIDE_LEG_SAMPLES); // capped at 100 points total
        assert!(!slide_leg_reached(
            [0.0, 0.0],
            [f32::NAN, 0.0],
            true,
            false,
            |_, _| false
        ));
    }

    #[test]
    fn shuffle_paths_timing_schedule_and_movement_helpers() {
        let (actors, shuffle, mut world) = shuffle_fixture();
        assert!(validate_shuffle(&actors, &shuffle, &world));
        assert_eq!(
            shuffle_swap_paths(&shuffle, 1, 2).unwrap(),
            (vec![1, 2], vec![2, 5, 4, 1])
        );
        assert!(shuffle_swap_paths(&shuffle, 1, 99).is_none());
        let points = world.point_pos.clone();
        assert_eq!(shuffle_swap_ms(&shuffle, 1, 2, &points), Some(6000));
        assert_eq!(
            shuffle_leg_ms(map_point(0.0, 0.0), map_point(20.0, 0.0), 1000),
            2000
        );
        assert_eq!(
            shuffle_leg_ms(map_point(0.0, 0.0), map_point(0.0, 0.0), 1000),
            0
        );
        // speedCm 0 clamps to 0.01 m/s (upstream Math.Max), though validation rejects 0.
        assert_eq!(
            shuffle_leg_ms(map_point(0.0, 0.0), map_point(5.0, 0.0), 0),
            500_000
        );

        let schedule = shuffle.schedule(&actors, &world).unwrap();
        assert!(schedule.cat.is_none());
        assert_eq!(schedule.ends, 1);
        assert_eq!((schedule.say, schedule.ring), (500, 400134));
        assert_eq!(schedule.after, vec![400134]);
        assert_eq!(schedule.swaps.len(), 1);
        let swap = &schedule.swaps[0];
        assert_eq!(
            (swap.from, swap.to, swap.start_ms, swap.duration_ms),
            (1, 2, 0, 6000)
        );
        assert_eq!(swap.straight.len(), 1);
        let straight = &swap.straight[0];
        assert_eq!(
            (
                straight.from_point,
                straight.to_point,
                straight.speed_cm,
                straight.duration_ms
            ),
            (1, 2, 1000, 2000)
        );
        assert_eq!(straight.face, 90.0);
        assert_eq!(
            swap.round.iter().map(|leg| leg.duration_ms).sum::<i64>(),
            6000
        );
        assert_eq!((schedule.rings_at_ms, schedule.say_at_ms), (6300, 6300));

        let notify = straight.movement_notify(99, 1234);
        assert_eq!(notify.uid, 99);
        assert_eq!(
            notify.trans_type,
            MovementTransitionType::MoveTransNormal as i32
        );
        let info = notify.movement_info.unwrap();
        assert_eq!(info.server_time, 1234);
        assert_eq!(info.move_duration, 2000);
        assert_eq!(info.face, 90.0);
        assert_eq!(info.move_type, MovementType::MoveTypeWalk as i32);
        let pos = info.pos.unwrap();
        assert_eq!((pos.x, pos.y, pos.z), (0.0, 0.0, 0.0));
        let walk = info.movement_walk.unwrap();
        assert_eq!(
            (walk.dir, walk.speed, walk.acc, walk.end_height),
            (90.0, 10.0, 0.0, 0.0)
        );

        let mut cat_shuffle = shuffle.clone();
        cat_shuffle.cat_npc = 400133;
        cat_shuffle.cat_from = 3;
        assert!(validate_shuffle(&actors, &cat_shuffle, &world));
        let schedule = cat_shuffle.schedule(&actors, &world).unwrap();
        let cat = schedule.cat.unwrap();
        assert_eq!(
            (
                cat.npc,
                cat.from,
                cat.hidden,
                cat.speed_cm,
                cat.lead_ms,
                cat.walk_start_ms,
                cat.end_ms
            ),
            (400133, 3, 2, 500, 3000, 3000, 11000)
        );
        assert_eq!(cat.legs.len(), 1);
        assert_eq!(cat.legs[0].duration_ms, 8000);
        assert_eq!(schedule.swaps[0].start_ms, 11300);
        assert_eq!(schedule.rings_at_ms, 11300 + 6000 + 300);

        // Missing MonsterTemplate speed falls back to 300 cm/s.
        world.speeds.remove(&400133);
        let schedule = cat_shuffle.schedule(&actors, &world).unwrap();
        let cat = schedule.cat.unwrap();
        assert_eq!(cat.speed_cm, 300);
        assert_eq!(cat.legs[0].duration_ms, 13334);
        assert_eq!(cat.end_ms, 16334);
        assert_eq!(schedule.swaps[0].start_ms, 16634);

        let mut invalid = shuffle.clone();
        invalid.lanes.remove(&2);
        assert!(invalid.schedule(&actors, &world).is_none());
        let mut invalid = cat_shuffle.clone();
        invalid.cat_from = 999;
        assert!(invalid.schedule(&actors, &world).is_none());
    }

    #[test]
    fn shuffle_board_is_atomic_tracks_the_hidden_bell_and_ignores_duplicate_rings() {
        let bells = vec![
            actor(400138, 1, &[]),
            actor(400138, 2, &[]),
            actor(400138, 3, &[]),
            actor(400134, 3, &[]),
        ];
        let shuffle = Shuffle {
            bell: 400138,
            hidden: 2,
            swaps: vec![(2, 1), (1, 3)],
            lanes: HashMap::from([(1, 4), (2, 5), (3, 4)]),
            speed_cm: 1000,
            after: vec![400134],
            say: 500,
            ring: 400134,
            cat_npc: 0,
            cat_from: 0,
        };
        assert_eq!(shuffle.ends(), 3);
        let mut board = ShuffleBoard::start(&bells, &shuffle).unwrap();
        assert_eq!(board.bells, vec![1, 2, 3]);
        assert_eq!(board.hidden_slot, 1);
        assert_eq!(board.hidden_point(), 2);

        let first = board.apply_swap(2, 1).unwrap();
        assert_eq!(
            (first.from_slot, first.to_slot, first.hidden_point),
            (1, 0, 1)
        );
        assert_eq!(board.bells, vec![2, 1, 3]);
        let second = board.apply_swap(1, 3).unwrap();
        assert_eq!(
            (second.from_slot, second.to_slot, second.hidden_point),
            (1, 2, 3)
        );
        assert_eq!(board.bells, vec![2, 3, 1]);

        // A failure after an earlier swap leaves the board untouched.
        let before = board.clone();
        let mut bad = shuffle.clone();
        bad.swaps = vec![(3, 1), (1, 99)];
        assert!(board.apply_swaps(&bad).is_none());
        assert_eq!(board, before);
        let mut empty = shuffle.clone();
        empty.swaps.clear();
        assert!(board.apply_swaps(&empty).is_none());
        assert_eq!(board, before);
        assert!(board.apply_swap(1, 1).is_none());
        assert_eq!(board, before);

        let mut fresh = ShuffleBoard::start(&bells, &shuffle).unwrap();
        let transitions = fresh.apply_swaps(&shuffle).unwrap();
        assert_eq!(transitions.len(), 2);
        assert_eq!(fresh.hidden_point(), shuffle.ends());
        assert_eq!(fresh.bells, vec![2, 3, 1]);

        // The rings come once; repeating the final trigger changes nothing.
        assert!(fresh.show_rings());
        assert!(fresh.rings_shown);
        let shown = fresh.clone();
        assert!(!fresh.show_rings());
        assert_eq!(fresh, shown);

        assert!(ShuffleBoard::start(&bells[..0], &shuffle).is_none());
        let duplicate_bells = vec![actor(400138, 1, &[]), actor(400138, 1, &[])];
        assert!(ShuffleBoard::start(&duplicate_bells, &shuffle).is_none());
        let mut missing_hidden = shuffle.clone();
        missing_hidden.hidden = 99;
        assert!(ShuffleBoard::start(&bells, &missing_hidden).is_none());
    }

    #[test]
    fn shuffle_actor_visibility_and_say_notify_helpers() {
        let actors = vec![
            actor(400131, 25, &[]),
            actor(400134, 1, &[]),
            actor(400135, 2, &[]),
        ];
        let shuffle = Shuffle {
            bell: 400138,
            hidden: 1,
            swaps: vec![(1, 2)],
            lanes: HashMap::from([(1, 4), (2, 5)]),
            speed_cm: 1000,
            after: vec![400134, 400135],
            say: 500,
            ring: 400134,
            cat_npc: 0,
            cat_from: 0,
        };
        let hidden = shuffle_step_actors(&actors, &shuffle, false);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].npc, 400131);
        let shown = shuffle_step_actors(&actors, &shuffle, true);
        assert_eq!(shown, actors);
        // The helper is pure: repeated calls use the same source actors.
        assert_eq!(shuffle_step_actors(&actors, &shuffle, false), hidden);

        let notify = shuffle_say_notify(5310002, 12345);
        assert_eq!(notify.source, MsgSource::Npc as i32);
        assert_eq!(notify.chat_id, 5310002);
        assert_eq!(notify.player_id, 12345);
        assert_eq!(notify.camp_index, 0);
        assert_eq!(notify.guild_id, 0);
    }

    struct RecordingMechanicsWorld {
        resolver: TestWorld,
        checks: usize,
        fail_at: Option<usize>,
        applied: Vec<MechanicsEffect>,
        serial: i64,
    }

    impl RecordingMechanicsWorld {
        fn new(resolver: TestWorld) -> Self {
            Self {
                resolver,
                checks: 0,
                fail_at: None,
                applied: Vec::new(),
                serial: 900_000,
            }
        }
    }

    impl ScriptedMechanicsWorld for RecordingMechanicsWorld {
        fn mechanics_preflight(
            &mut self,
            effect: &MechanicsEffect,
            scene: i64,
            actors: &SceneActors,
        ) -> bool {
            let _ = (scene, actors, effect);
            self.checks += 1;
            self.fail_at != Some(self.checks)
        }

        fn mechanics_apply(
            &mut self,
            effect: &MechanicsEffect,
            scene: i64,
            actors: &mut SceneActors,
        ) {
            if let MechanicsEffect::ShuffleActors { wanted, .. } = effect {
                let resolver = self.resolver.clone();
                let mut serial = self.serial;
                let result = actors.sync_runtime(wanted, &resolver, self, scene, 1, &mut serial, 0);
                self.serial = serial;
                assert!(result.is_some(), "preflighted actor sync must commit");
                return;
            }
            self.applied.push(effect.clone());
        }
    }

    // The fake world only needs the actor-world half while materializing rings.
    impl SceneActorWorld for RecordingMechanicsWorld {
        fn actor_spawned(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            _actor: &SceneActorInstance,
            _placement: ActorPlacement,
            _buffs: &[ActorBuff],
        ) {
        }
        fn actor_destroyed(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            _actor: &SceneActorInstance,
            _placement: ActorPlacement,
        ) {
        }
        fn actor_buffs_changed(
            &mut self,
            _scene: i64,
            _instance_id: i64,
            _actor: &SceneActorInstance,
            _placement: ActorPlacement,
            _buffs: &[ActorBuff],
            _delta: &ActorBuffDelta,
        ) {
        }
    }

    #[test]
    fn mechanics_slide_batch_is_atomic_repeatable_and_cleans_buffs() {
        let resolver = test_world();
        let slide = Slide {
            side_cm: 800,
            down_cm: 3000,
            end_skill: 600,
            camera: 14,
            buff: 100,
        };
        let mut runtime = MechanicsRuntime::default();
        let mut world = RecordingMechanicsWorld::new(resolver.clone());
        let started = runtime
            .start_slides(&[7, 8, 7], &slide, &resolver, &mut world, 1)
            .unwrap();
        assert_eq!(started.len(), 2);
        assert_eq!(world.applied, started);
        assert_eq!(
            runtime
                .start_slides(&[7, 8], &slide, &resolver, &mut world, 1)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(world.applied.len(), 4);
        assert_eq!(runtime.players[&7].slide_buffs.len(), 2);

        // The second player's rejection rolls back the first player's start too.
        let before = runtime.players.clone();
        let applied = world.applied.len();
        world.fail_at = Some(world.checks + 2);
        assert!(runtime
            .start_slides(&[7, 8], &slide, &resolver, &mut world, 1)
            .is_none());
        assert_eq!(runtime.players.len(), before.len());
        for (id, player) in before {
            assert_eq!(runtime.players[&id].slide, player.slide);
            assert_eq!(runtime.players[&id].slide_buffs, player.slide_buffs);
        }
        assert_eq!(world.applied.len(), applied);
        world.fail_at = None;

        let ended = runtime
            .end_slides(&[7, 7, 9], &slide, &resolver, &mut world, 1)
            .unwrap();
        assert_eq!(ended.len(), 1);
        assert!(!runtime.players[&7].slide.is_sliding());
        assert_eq!(runtime.players[&7].slide_buffs.len(), 2); // end does not clear the buff
        let cleanup = runtime.clear_player(7, &mut world, 1);
        assert_eq!(cleanup.len(), 1);
        let MechanicsEffect::SlideCleanup { stop, buffs, .. } = &cleanup[0] else {
            panic!("expected cleanup");
        };
        assert!(stop.is_none());
        assert_eq!(buffs.len(), 2);
        assert!(!runtime.players.contains_key(&7));
        assert!(runtime.clear_player(7, &mut world, 1).is_empty());

        // Invalid end animation rejects the batch without stopping either player.
        runtime
            .start_slides(&[7, 8], &slide, &resolver, &mut world, 1)
            .unwrap();
        let before = runtime.players.clone();
        let bad = Slide {
            end_skill: 999,
            ..slide
        };
        assert!(runtime
            .end_slides(&[7, 8], &bad, &resolver, &mut world, 1)
            .is_none());
        for (id, player) in before {
            assert_eq!(runtime.players[&id].slide, player.slide);
        }
        let cleanup = runtime.clear_player(8, &mut world, 1);
        assert!(matches!(
            &cleanup[0],
            MechanicsEffect::SlideCleanup { stop: Some(_), .. }
        ));

        // Persistence cleanup removes only owned keys, including stale non-sliding data.
        let mut player = PlayerMechanics::default();
        player.slide.state = Some(0);
        player.slide.speed = Some([1, 2]);
        assert_eq!(
            clear_player_custom_data(&mut player),
            vec![SLIDE_STATE_DATA, SLIDE_SPEED_DATA]
        );
        assert_eq!(player, PlayerMechanics::default());
        assert!(clear_player_custom_data(&mut player).is_empty());
    }

    #[test]
    fn mechanics_shuffle_boundaries_rollback_and_cleanup() {
        let (actors, mut shuffle, resolver) = shuffle_fixture();
        shuffle.cat_npc = 400133;
        shuffle.cat_from = 3;
        let mut runtime = MechanicsRuntime::default();
        let mut world = RecordingMechanicsWorld::new(resolver.clone());
        let visible = shuffle_step_actors(&actors, &shuffle, false);
        let mut live = SceneActors::new();
        assert!(live.sync(&visible, &resolver).is_some());
        let start = runtime
            .start_shuffle(
                1, 42, &actors, &shuffle, &resolver, 1_000, &mut live, &mut world,
            )
            .unwrap();
        assert_eq!(start.len(), 1); // Katie joins the initial actor set
        assert!(live.active().iter().any(|actor| actor.npc() == 400133));
        assert!(runtime
            .start_shuffle(1, 42, &actors, &shuffle, &resolver, 9_999, &mut live, &mut world)
            .unwrap()
            .is_empty());

        assert!(runtime
            .advance_shuffle(1, 3_999, &mut live, &mut world)
            .unwrap()
            .is_empty());
        let walk = runtime
            .advance_shuffle(1, 4_000, &mut live, &mut world)
            .unwrap();
        assert_eq!(walk.len(), 1);
        assert!(matches!(&walk[0], MechanicsEffect::ShuffleWalk { .. }));
        assert!(runtime
            .advance_shuffle(1, 4_001, &mut live, &mut world)
            .unwrap()
            .is_empty());

        // Swap starts at 11300 relative to origin; the board changes only at its end.
        let applied = world.applied.len();
        world.fail_at = Some(world.checks + 1);
        let before = runtime.shuffles[&1].board.clone();
        assert!(runtime
            .advance_shuffle(1, 12_300, &mut live, &mut world)
            .is_none());
        assert_eq!(runtime.shuffles[&1].next_swap, 0);
        assert_eq!(runtime.shuffles[&1].board, before);
        assert_eq!(world.applied.len(), applied);
        world.fail_at = None;
        assert!(matches!(
            &runtime
                .advance_shuffle(1, 12_300, &mut live, &mut world)
                .unwrap()[0],
            MechanicsEffect::ShuffleSwap { .. }
        ));
        assert_eq!(runtime.shuffles[&1].board.hidden_point(), 2);
        assert!(runtime
            .advance_shuffle(1, 18_299, &mut live, &mut world)
            .unwrap()
            .is_empty());
        assert_eq!(runtime.shuffles[&1].board.hidden_point(), 2);
        assert!(runtime
            .advance_shuffle(1, 18_300, &mut live, &mut world)
            .unwrap()
            .is_empty());
        assert_eq!(runtime.shuffles[&1].board.hidden_point(), 1);
        assert!(runtime
            .advance_shuffle(1, 18_599, &mut live, &mut world)
            .unwrap()
            .is_empty());

        let finish = runtime
            .advance_shuffle(1, 18_600, &mut live, &mut world)
            .unwrap();
        assert_eq!(finish.len(), 2);
        assert!(matches!(&finish[0], MechanicsEffect::ShuffleActors { .. }));
        assert!(matches!(&finish[1], MechanicsEffect::ShuffleSay { .. }));
        assert!(runtime.shuffles[&1].board.rings_shown);
        assert_eq!(
            live.active()
                .iter()
                .filter(|actor| actor.npc() == 400134)
                .count(),
            1
        );
        assert!(runtime
            .advance_shuffle(1, 99_999, &mut live, &mut world)
            .unwrap()
            .is_empty());
        assert!(runtime.clear_shuffle(1));
        assert!(!runtime.clear_shuffle(1));
        assert!(runtime
            .advance_shuffle(1, 99_999, &mut live, &mut world)
            .is_none());
    }

    #[test]
    fn clear_policy_parse_is_strict_and_attaches_to_the_terminal_step() {
        assert_eq!(
            parse_scene_clear_policy(&serde_json::json!({})).unwrap(),
            SceneClearPolicy::default()
        );
        assert_eq!(
            parse_scene_clear_policy(&serde_json::json!({"continueAfterMs": u64::MAX})).unwrap(),
            SceneClearPolicy {
                continue_after_ms: u64::MAX,
                leaves_after_clear: false,
            }
        );
        assert_eq!(
            parse_scene_clear_policy(&serde_json::json!({"leavesAfterClear": true})).unwrap(),
            SceneClearPolicy {
                continue_after_ms: 0,
                leaves_after_clear: true,
            }
        );
        for bad in [
            serde_json::json!({"continueAfterMs": -1}),
            serde_json::json!({"continueAfterMs": 1.5}),
            serde_json::json!({"continueAfterMs": "1"}),
            serde_json::json!({"continueAfterMs": 1, "leavesAfterClear": true}),
            serde_json::json!({"leavesAfterClear": 1}),
            serde_json::json!({"leavesAfterClear": null}),
            serde_json::json!([]),
        ] {
            assert!(parse_scene_clear_policy(&bad).is_none(), "{bad}");
        }

        let value = serde_json::json!({
            "name": "delayed",
            "continueAfterMs": 1000,
            "steps": [
                {"quest": 1, "stage": "one", "complete": [{"message": 11}]},
                {"quest": 2, "stage": "two", "complete": [{"message": 12}]}
            ]
        });
        let scene = parse_scene(Some(1), &value).unwrap();
        assert_eq!(scene.continue_after_ms(), 1000);
        assert_eq!(
            scene.steps[0].mechanics.clear_policy,
            SceneClearPolicy::default()
        );
        assert_eq!(
            scene.steps[1].mechanics.clear_policy.continue_after_ms,
            1000
        );
        let mut continued = value.clone();
        continued["continuesTo"] = serde_json::json!(2);
        let continued_scene = parse_scene(Some(1), &continued).unwrap();
        assert_eq!(continued_scene.continues_to, 2);
        assert_eq!(continued_scene.continue_after_ms(), 1_000);
        continued["continueAfterMs"] = serde_json::json!(0);
        let default_delay = parse_scene(Some(1), &continued).unwrap();
        assert_eq!(default_delay.continue_after_ms(), 3_000);
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(1),
            serde_json::json!(1.5),
            serde_json::json!("2"),
            serde_json::json!(null),
        ] {
            let mut scene = value.clone();
            scene["continuesTo"] = invalid;
            assert!(parse_scene(Some(1), &scene).is_none());
        }
    }

    #[test]
    fn continuation_boundaries_repeat_claims_and_cleanup_are_safe() {
        let mut runtime = MechanicsRuntime::default();
        let first = runtime
            .schedule_continuation(7, 1000201, 1000301, 1000, 500)
            .unwrap();
        assert_eq!(first.due_at_ms, 1500);
        assert!(runtime.due_continuations(1499).is_empty());
        assert!(runtime.take_continuation(7, 1000201, 1499).is_none());
        assert_eq!(
            runtime.schedule_continuation(7, 1000201, 1000301, 1000, 900),
            Some(first),
            "a repeated arm must not extend the deadline"
        );
        assert!(runtime
            .schedule_continuation(7, 1000201, 999, 1000, 900)
            .is_none());
        assert_eq!(runtime.continuations[&7], first);
        assert!(runtime
            .schedule_continuation(8, 1000201, 1000201, 0, 0)
            .is_none());
        assert!(runtime
            .schedule_continuation(0, 1000201, 1000301, 0, 0)
            .is_none());

        runtime
            .schedule_continuation(3, 1000201, 1000301, 0, 1500)
            .unwrap();
        assert_eq!(
            runtime
                .due_continuations(1500)
                .iter()
                .map(|continuation| continuation.instance_id)
                .collect::<Vec<_>>(),
            vec![3, 7]
        );
        assert!(runtime.take_continuation(7, 999, 1500).is_none());
        assert!(runtime.continuations.contains_key(&7));
        assert_eq!(runtime.take_continuation(7, 1000201, 1500), Some(first));
        assert!(runtime.take_continuation(7, 1000201, 1500).is_none());
        assert!(runtime.clear_continuation(3));
        assert!(!runtime.clear_continuation(3));
        runtime
            .schedule_continuation(9, 1, 2, 1, u64::MAX - 1)
            .unwrap();
        assert_eq!(runtime.continuations[&9].due_at_ms, u64::MAX);
        runtime.clear_instance(9);
        assert!(runtime.continuations.is_empty());
        runtime.clear_instance(9);
    }

    #[test]
    fn ignore_matching_and_overlap_fail_closed() {
        let value = serde_json::json!({
            "name": "ignore",
            "steps": [{"quest": 1, "stage": "guess",
                       "complete": [{"message": 11}], "ignore": [{"message": 12}]}]
        });
        let scene = parse_scene(Some(1), &value).unwrap();
        let step = &scene.steps[0];
        assert_eq!(
            match_scripted_trigger(step, TriggerKind::Message, 11),
            Some(ScriptedTriggerMatch::Complete(0))
        );
        assert_eq!(
            match_scripted_trigger(step, TriggerKind::Message, 12),
            Some(ScriptedTriggerMatch::Ignore)
        );
        assert_eq!(match_scripted_trigger(step, TriggerKind::Message, 13), None);
        assert_eq!(match_scripted_trigger(step, TriggerKind::Point, 11), None);

        let mut overlap = value.clone();
        overlap["steps"][0]["ignore"] = serde_json::json!([{"message": 11}]);
        assert!(parse_scene(Some(1), &overlap).is_none());
        assert_eq!(
            match_scripted_trigger(
                &ScriptedStep {
                    quest: 1,
                    stage: "ambiguous".into(),
                    story: 0,
                    complete: vec![Trigger {
                        kind: TriggerKind::Message,
                        id: 11,
                        radius: 0.0,
                        interaction: false,
                    }],
                    ignore: vec![Trigger {
                        kind: TriggerKind::Message,
                        id: 11,
                        radius: 0.0,
                        interaction: false,
                    }],
                    actors: Vec::new(),
                    companions: Vec::new(),
                    teleport_after: 0,
                    fight: Vec::new(),
                    mechanics: StepMechanics::default(),
                    all: false,
                    hold_after_ms: 0,
                },
                TriggerKind::Message,
                11,
            ),
            None
        );
        for bad in [
            serde_json::json!([{"message": -1}]),
            serde_json::json!([{"message": 1.5}]),
            serde_json::json!([{"region": 1, "radius": -1}]),
            serde_json::json!([{"region": 1}]),
            serde_json::json!([{"point": 1, "radius": 1}]),
            serde_json::json!([{"plot": 1}]),
            serde_json::json!([{}]),
            serde_json::json!({}),
        ] {
            let mut scene = value.clone();
            scene["steps"][0]["ignore"] = bad;
            assert!(parse_scene(Some(1), &scene).is_none());
        }
    }

    #[test]
    fn interaction_completion_matching_is_distinct_and_fails_closed() {
        let value = serde_json::json!({
            "name": "interaction",
            "steps": [{"quest": 1, "stage": "pickup",
                       "complete": [{"interaction": 40004601}, {"point": 37, "radius": 4}]}]
        });
        let scene = parse_scene(Some(1), &value).unwrap();
        let step = &scene.steps[0];
        assert!(step.complete[0].is_interaction());
        assert_eq!(step.complete[0].kind, TriggerKind::Message);
        assert_eq!(match_scripted_interaction(step, 40004601), Some(0));
        assert_eq!(match_scripted_interaction(step, 40004602), None);
        assert_eq!(match_scripted_interaction(step, 0), None);
        assert_eq!(
            match_scripted_trigger(step, TriggerKind::Message, 40004601),
            None,
            "an interaction id must not be treated as a dungeon message"
        );

        let mut ignored = value.clone();
        ignored["steps"][0]["ignore"] = serde_json::json!([{"interaction": 40004601}]);
        assert!(parse_scene(Some(1), &ignored).is_none());
        let mut mixed = value.clone();
        mixed["steps"][0]["complete"][0] = serde_json::json!({
            "interaction": 40004601, "message": 40004601
        });
        assert!(parse_scene(Some(1), &mixed).is_none());
        let mut cross_kind = value.clone();
        cross_kind["steps"][0]["complete"] = serde_json::json!([
            {"interaction": 40004601}, {"message": 40004601}
        ]);
        assert!(parse_scene(Some(1), &cross_kind).is_none());
        let mut radius = value.clone();
        radius["steps"][0]["complete"][0]["radius"] = serde_json::json!(1);
        assert!(parse_scene(Some(1), &radius).is_none());

        let mut duplicate = value.clone();
        duplicate["steps"][0]["complete"] = serde_json::json!([
            {"interaction": 40004601}, {"interaction": 40004601}
        ]);
        assert!(parse_scene(Some(1), &duplicate).is_none());
        let mut duplicate_step = step.clone();
        duplicate_step.complete.push(step.complete[0].clone());
        assert_eq!(match_scripted_interaction(&duplicate_step, 40004601), None);
    }

    fn reaction_fixture() -> (Vec<SceneActor>, StepMechanics, TestWorld) {
        let (mut actors, shuffle, mut world) = shuffle_fixture();
        actors.push(actor(400131, 3, &[]));
        world.chats.extend([5310003, 5310004, 5310008, 5310009]);
        world.buffs.extend([5402101, 5402201]);
        let mechanics = StepMechanics {
            guides: None,
            cannon: None,
            ride: None,
            slide: None,
            shuffle: Some(shuffle),
            reaction: Some(StepReaction {
                speaker: 400131,
                start: vec![5310008],
                ignored: ReactionEffect {
                    say: 5310004,
                    buff: 5402201,
                    on: 400138,
                },
                complete: ReactionEffect {
                    say: 5310003,
                    buff: 5402101,
                    on: 400138,
                },
            }),
            shelter: None,
            seek: None,
            clear_policy: SceneClearPolicy::default(),
        };
        (actors, mechanics, world)
    }

    #[test]
    fn reaction_parse_and_validation_reject_unknown_or_ambiguous_rules() {
        let value = serde_json::json!({
            "speaker": 400131, "start": [5310008],
            "ignored": {"say": 5310004, "buff": 5402201, "on": 400138},
            "complete": {"say": 5310003, "buff": 5402101, "on": 400138},
            "why": "shell game"
        });
        assert_eq!(
            parse_reaction(&value).unwrap(),
            StepReaction {
                speaker: 400131,
                start: vec![5310008],
                ignored: ReactionEffect {
                    say: 5310004,
                    buff: 5402201,
                    on: 400138
                },
                complete: ReactionEffect {
                    say: 5310003,
                    buff: 5402101,
                    on: 400138
                },
            }
        );
        for bad in [
            serde_json::json!({"speaker": 400131, "start": [], "ignored": {}, "complete": {}}),
            serde_json::json!({"speaker": 400131, "start": [1], "ignored": {"say": 1, "buff": 1}, "complete": {"say": 1, "buff": 1, "on": 1}}),
            serde_json::json!({"speaker": 400131, "start": [1], "ignored": {"say": 1, "buff": 1, "on": 1, "extra": 2}, "complete": {"say": 1, "buff": 1, "on": 1}}),
            serde_json::json!({"speaker": 400131, "start": [1], "ignored": {"say": 1, "buff": 1, "on": 1}, "complete": {"say": 1, "buff": 1, "on": 1}, "extra": 2}),
            serde_json::json!({"speaker": 400131, "start": [1], "ignored": {"say": 1, "buff": 1, "on": 1}, "complete": {"say": 1, "buff": 1, "on": 1}, "why": 2}),
        ] {
            assert!(parse_reaction(&bad).is_none(), "{bad}");
        }

        let (actors, mechanics, world) = reaction_fixture();
        assert!(validate_reaction(&actors, &mechanics, &world));
        let mut bad = mechanics.clone();
        bad.shuffle = None;
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().speaker = 999;
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().start = vec![999];
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().ignored.say = 999;
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().complete.buff = 999;
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().complete.on = 400134;
        assert!(!validate_reaction(&actors, &bad, &world));
        let mut bad = mechanics.clone();
        bad.reaction.as_mut().unwrap().ignored.buff = 0;
        assert!(!validate_reaction(&actors, &bad, &world));
    }

    #[test]
    fn reaction_runtime_requires_explicit_uids_and_cleans_transient_buffs() {
        let (actors, mechanics, resolver) = reaction_fixture();
        let mut live = SceneActors::new();
        let mut world = FakeWorld::default();
        let mut serial = 0;
        live.sync_runtime(&actors, &resolver, &mut world, 42, 7, &mut serial, 100)
            .unwrap();
        let speaker = live
            .active()
            .iter()
            .find(|actor| actor.npc() == 400131)
            .unwrap()
            .uid;
        let bell = live
            .active()
            .iter()
            .find(|actor| actor.npc() == 400138)
            .unwrap()
            .uid;
        let bell_after_swap = live
            .active()
            .iter()
            .find(|actor| actor.npc() == 400138 && actor.point() == 2)
            .unwrap()
            .uid;
        let ring = live
            .active()
            .iter()
            .find(|actor| actor.npc() == 400134)
            .unwrap()
            .uid;
        assert_eq!(
            shuffle_bell_uid_at_point(&actors, &live, mechanics.shuffle.as_ref().unwrap(), 1),
            Some(bell_after_swap)
        );
        assert_eq!(
            shuffle_bell_uid_at_point(&actors, &live, mechanics.shuffle.as_ref().unwrap(), 99),
            None
        );

        let start = plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Start,
            speaker,
            None,
            &live,
            &resolver,
        )
        .unwrap();
        assert_eq!(start.chats.len(), 1);
        assert_eq!(start.chats[0].chat_id, 5310008);
        assert_eq!(start.chats[0].player_id, speaker as i64);
        assert!(start.buff.is_none());
        assert!(plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Start,
            ring,
            None,
            &live,
            &resolver,
        )
        .is_none());

        let ignored = plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Ignored,
            speaker,
            Some(bell),
            &live,
            &resolver,
        )
        .unwrap();
        assert_eq!(ignored.chats[0].chat_id, 5310004);
        assert!(plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Ignored,
            speaker,
            Some(ring),
            &live,
            &resolver,
        )
        .is_none());
        assert!(plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Complete,
            speaker,
            None,
            &live,
            &resolver,
        )
        .is_none());
        let before = live.buffs(bell).unwrap().to_vec();
        let mut bad_plan = ignored.clone();
        bad_plan.buff.as_mut().unwrap().config_id = 999;
        assert!(apply_reaction_buff(
            &bad_plan,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            100,
        )
        .is_none());
        assert_eq!(live.buffs(bell).unwrap(), before);

        let mut stale_plan = ignored.clone();
        stale_plan.buff.as_mut().unwrap().actor.point = 99;
        let events_before_stale = world.events.len();
        assert!(apply_reaction_buff(
            &stale_plan,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            100,
        )
        .is_none());
        assert_eq!(live.buffs(bell).unwrap(), before);
        assert_eq!(world.events.len(), events_before_stale);

        let delta = apply_reaction_buff(
            &ignored,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            100,
        )
        .unwrap();
        assert_eq!(delta.added[0].config_id, 5402201);
        assert_eq!(live.buffs(bell).unwrap()[0].config_id, 5402201);
        let first_wrong = delta.added[0].clone();
        let events = world.events.len();
        let replay = apply_reaction_buff(
            &ignored,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            100,
        )
        .unwrap();
        assert_eq!(replay.removed_guids, vec![first_wrong.guid]);
        assert_eq!(replay.added.len(), 1);
        assert_eq!(replay.added[0].config_id, 5402201);
        assert_ne!(replay.added[0].guid, first_wrong.guid);
        assert_eq!(live.buffs(bell).unwrap()[0].config_id, 5402201);
        assert_eq!(ignored.chats[0].chat_id, 5310004);
        let replay_events = &world.events[events..];
        assert_eq!(replay_events.len(), 2, "replay emits remove then add");
        assert!(matches!(
            &replay_events[0],
            FakeEvent::Buffs { uid, buffs, added, removed_guids }
                if *uid == bell
                    && buffs.is_empty()
                    && added.is_empty()
                    && removed_guids == &vec![first_wrong.guid]
        ));
        assert!(matches!(
            &replay_events[1],
            FakeEvent::Buffs { uid, buffs, added, removed_guids }
                if *uid == bell
                    && buffs == &vec![5402201]
                    && added == &vec![5402201]
                    && removed_guids.is_empty()
        ));

        let complete = plan_reaction(
            &actors,
            &mechanics,
            ReactionEvent::Complete,
            speaker,
            Some(bell),
            &live,
            &resolver,
        )
        .unwrap();
        apply_reaction_buff(
            &complete,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            150,
        )
        .unwrap();
        assert!(live
            .buffs(bell)
            .unwrap()
            .iter()
            .any(|buff| buff.config_id == 5402101));

        let wrong_before_refresh = live
            .buffs(bell)
            .unwrap()
            .iter()
            .find(|buff| buff.config_id == 5402201)
            .unwrap()
            .clone();
        let refreshed = apply_reaction_buff(
            &ignored,
            &mut live,
            &resolver,
            &mut world,
            42,
            7,
            &mut serial,
            61_000,
        )
        .unwrap();
        assert_eq!(refreshed.removed_guids, vec![wrong_before_refresh.guid]);
        assert_eq!(refreshed.added.len(), 1);
        assert_eq!(refreshed.added[0].config_id, 5402201);
        assert_ne!(refreshed.added[0].guid, wrong_before_refresh.guid);
        assert!(live
            .buffs(bell)
            .unwrap()
            .iter()
            .any(|buff| buff.config_id == 5402101));

        live.sync_runtime(&actors, &resolver, &mut world, 42, 7, &mut serial, 62_000)
            .unwrap();
        assert!(live.buffs(bell).unwrap().is_empty());
        assert!(world.events.iter().any(|event| matches!(
            event, FakeEvent::Buffs { added, .. } if added == &[5402201]
        )));
    }

    #[test]
    fn shell_game_interaction_mapping_uses_ring_uid_and_post_swap_bell_slot() {
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let scene = parse_scene(Some(3120703), &doc["scenes"]["3120703"]).unwrap();
        let step = &scene.steps[1];
        let resolver = shell_game_resolver();
        let temp = temp_game_data(&[
            (
                "NPCConfig.json",
                serde_json::json!({
                    "400131": {"_iID": 400131, "_iNPCType": 2, "_iInteractID": []},
                    "400132": {"_iID": 400132, "_iNPCType": 2, "_iInteractID": []},
                    "400134": {"_iID": 400134, "_iNPCType": 2, "_iInteractID": [5300040]},
                    "400135": {"_iID": 400135, "_iNPCType": 2, "_iInteractID": [5300040, 5300041, 5300043]},
                    "400136": {"_iID": 400136, "_iNPCType": 2, "_iInteractID": [5300042]},
                    "400138": {"_iID": 400138, "_iNPCType": 1, "_iInteractID": []}
                }),
            ),
            (
                "NPCInteractConfig.json",
                serde_json::json!({
                    "5300040": {"_iID": 5300040, "_iNPCCondition": 0,
                                "_kEXECAction": [["210", "11"]]},
                    "5300041": {"_iID": 5300041, "_iNPCCondition": 0,
                                "_kEXECAction": [["210", "12"]]},
                    "5300042": {"_iID": 5300042, "_iNPCCondition": 0,
                                "_kEXECAction": [["210", "12"]]},
                    "5300043": {"_iID": 5300043, "_iNPCCondition": 0,
                                "_kEXECAction": [["210", "11"], ["210", "12"]]}
                }),
            ),
        ]);
        let mut live = SceneActors::new();
        let mut runtime = MechanicsRuntime::default();
        let mut world = RecordingMechanicsWorld::new(resolver.clone());
        runtime
            .start_shuffle(
                77,
                3120703,
                &step.actors,
                step.mechanics.shuffle.as_ref().unwrap(),
                &resolver,
                100,
                &mut live,
                &mut world,
            )
            .unwrap();
        runtime
            .advance_shuffle(77, 100_000, &mut live, &mut world)
            .unwrap();
        let uid = |npc, point| {
            live.active()
                .iter()
                .find(|actor| actor.npc() == npc && actor.point() == point)
                .unwrap()
                .uid
        };
        let katie = uid(400134, 29);
        let wrong_centre = uid(400135, 31);
        let wrong_east = uid(400136, 30);
        let bell_west = uid(400138, 29);
        let bell_centre = uid(400138, 30);
        let bell_east = uid(400138, 31);

        let complete = plan_shell_game_reaction(
            step,
            &interaction_request(katie, 5300040),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .unwrap();
        assert_eq!(complete.chats[0].chat_id, 5310009);
        assert_eq!(complete.buff.unwrap().uid, bell_east);

        // Message 12 is shared by two rings. Only the request UID identifies
        // which ring, and therefore which post-swap Bell, receives the effect.
        let wrong_centre_plan = plan_shell_game_reaction(
            step,
            &interaction_request(wrong_centre, 5300041),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .unwrap();
        let wrong_east_plan = plan_shell_game_reaction(
            step,
            &interaction_request(wrong_east, 5300042),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .unwrap();
        assert_eq!(wrong_centre_plan.buff.unwrap().uid, bell_centre);
        assert_eq!(wrong_east_plan.buff.unwrap().uid, bell_west);
        assert_ne!(bell_centre, bell_west);

        // A complete message on a non-Katie ring is not evidence of a win.
        assert!(plan_shell_game_reaction(
            step,
            &interaction_request(wrong_centre, 5300040),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .is_none());
        // Two distinct action-210 messages are ambiguous and fail closed.
        assert_eq!(interaction_dungeon_message(&temp.data, 5300043), None);
        assert!(plan_shell_game_reaction(
            step,
            &interaction_request(wrong_centre, 5300043),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .is_none());
        assert!(plan_shell_game_reaction(
            step,
            &interaction_request(wrong_centre, 999),
            &temp.data,
            200,
            &live,
            &resolver,
        )
        .is_none());
    }

    #[test]
    fn embedded_shell_game_advances_both_rounds_and_cleans_between_them() {
        let doc: Value = serde_json::from_str(include_str!("scripted_scenes.json")).unwrap();
        let scene = parse_scene(Some(3120703), &doc["scenes"]["3120703"]).unwrap();
        let resolver = shell_game_resolver();
        for (index, step) in scene.steps.iter().enumerate() {
            assert!(validate_step_mechanics(
                &step.actors,
                &step.mechanics,
                &resolver
            ));
            let mut runtime = MechanicsRuntime::default();
            let mut world = RecordingMechanicsWorld::new(resolver.clone());
            let mut live = SceneActors::new();
            let start = runtime
                .start_shuffle(
                    77,
                    3120703,
                    &step.actors,
                    step.mechanics.shuffle.as_ref().unwrap(),
                    &resolver,
                    1_000,
                    &mut live,
                    &mut world,
                )
                .unwrap();
            assert_eq!(start.len(), 1);
            assert!(runtime
                .start_shuffle_reaction(
                    77,
                    &step.actors,
                    &step.mechanics,
                    &resolver,
                    &mut live,
                    &mut world,
                )
                .unwrap());
            assert!(
                !runtime
                    .start_shuffle_reaction(
                        77,
                        &step.actors,
                        &step.mechanics,
                        &resolver,
                        &mut live,
                        &mut world,
                    )
                    .unwrap(),
                "opening reaction lines are sent once"
            );
            let speaker = live
                .active()
                .iter()
                .find(|actor| actor.npc() == 400131)
                .unwrap()
                .uid;
            let effects = runtime
                .advance_shuffle(77, 100_000, &mut live, &mut world)
                .unwrap();
            assert!(effects
                .iter()
                .any(|effect| matches!(effect, MechanicsEffect::ShuffleSwap { .. })));
            assert!(effects
                .iter()
                .any(|effect| matches!(effect, MechanicsEffect::ShuffleActors { .. })));
            assert!(effects.iter().any(|effect| matches!(
                effect,
                MechanicsEffect::ShuffleSay { notify, .. }
                    if notify.chat_id == 5310002 && notify.player_id == speaker as i64
            )));
            let expected = if index == 0 { 31 } else { 29 };
            assert_eq!(runtime.shuffles[&77].board.hidden_point(), expected);
            assert!(runtime.shuffles[&77].board.rings_shown);
            assert!(runtime
                .advance_shuffle(77, 100_000, &mut live, &mut world)
                .unwrap()
                .is_empty());
            runtime.clear_instance(77);
            assert!(runtime.shuffles.is_empty());
            assert!(runtime
                .advance_shuffle(77, 100_000, &mut live, &mut world)
                .is_none());
        }
    }
}
