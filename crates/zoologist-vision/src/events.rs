//! Turning tracks and motion into events (plan Step 5.2).
//!
//! An event is what the UI lists and the store saves: a confirmed track (person, vehicle,
//! animal), or a period of motion in which no object was found (`motion`).

use chrono::{DateTime, Utc};
use zoologist_core::config::MotionConfig;
use zoologist_core::{BBox, CameraId, Frame, Label};

use std::collections::HashMap;

use crate::tracker::{BestCrop, Track, TrackEvent, median};

/// Motion stops counting as continuous after a gap this long.
const MOTION_GAP_MS: i64 = 1000;
/// A motion event ends after this long without motion.
const MOTION_END_MS: i64 = 5000;
/// Something warm is an animal when it moves this far, in diagonals of its own box...
const WARM_TRAVEL: f32 = 0.5;
/// ...or is this far down the picture: an animal may stand and feed. What is warm, higher up and
/// stays in place is the sun behind the trees or on their trunks.
const WARM_GROUND: f32 = 0.64;
/// A step from one frame to the next longer than this, in diagonals of the box, is no movement:
/// another spot became the largest.
const WARM_JUMP: f32 = 1.0;
/// Fewer frames than this at one spot say nothing about movement.
const WARM_LEG_FRAMES: usize = 5;
/// Warm motion this close in time to a person or a moving vehicle is theirs. Much longer, and a
/// deer taken for a person for a moment hides the next deer.
const PEOPLE_NEAR_MS: i64 = 20_000;
/// The detector class of motion on a thermal camera.
pub const WARM_CLASS: &str = "warm";
/// An animal's event stays open this long after a linked camera last saw something there.
const LINKED_END_MS: i64 = 5000;
/// But no longer than this after the camera itself last saw the animal.
const LINKED_MAX_MS: i64 = 60_000;

/// An animal found again overlapping its last box less than this has moved.
const SAME_SPOT_IOU: f32 = 0.3;

/// Identifies an event before the store has given it an id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EventKey {
    pub camera_id: CameraId,
    pub source: EventSource,
}

/// What an event came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventSource {
    Track(u64),
    Motion(u64),
}

/// A change to an event.
#[derive(Clone, Debug)]
pub enum EventUpdate {
    Started {
        key: EventKey,
        label: Label,
        raw_class: Option<String>,
        started_at: DateTime<Utc>,
        score: f32,
        snapshot: Frame,
        bbox: Option<BBox>,
    },
    Updated {
        key: EventKey,
        top_score: f32,
        best: Option<BestCrop>,
    },
    Ended {
        key: EventKey,
        ended_at: DateTime<Utc>,
        top_score: f32,
        median_score: f32,
        /// Best crops for species classification (empty for motion events).
        crops: Vec<BestCrop>,
        /// Whether the object ever moved (always true for plain motion).
        moved: bool,
        /// What a motion event turned out to be, when that is more than motion.
        became: Option<Label>,
    },
}

impl EventUpdate {
    /// The event this update belongs to.
    pub fn key(&self) -> &EventKey {
        match self {
            EventUpdate::Started { key, .. }
            | EventUpdate::Updated { key, .. }
            | EventUpdate::Ended { key, .. } => key,
        }
    }
}

/// The event of one object: usually one track, but the tracker may lose an animal and find it
/// again as a new track while the event is still open.
#[derive(Clone)]
struct Visit {
    label: Label,
    /// Where it was last seen.
    last_bbox: BBox,
    /// When the current event started (a long visit is cut into several events).
    started_at: DateTime<Utc>,
    /// Its tracks that are still followed.
    open: Vec<u64>,
    /// What its tracks that have ended left, since `started_at`.
    last_detected: Option<DateTime<Utc>>,
    scores: Vec<f32>,
    moved: bool,
    /// The views of the track the detector was surest of, and that score. They name the
    /// animal alone: another track may be the animal half hidden, which SpeciesNet takes for
    /// something else (a marten's back behind a snow bank looked like a bird), and averaged in,
    /// it would leave the animal unnamed.
    crops: Vec<BestCrop>,
    crops_score: f32,
}

impl Visit {
    fn new(track: &Track) -> Self {
        Self {
            label: track.label,
            last_bbox: track.bbox,
            started_at: track.first_seen,
            open: vec![track.id],
            last_detected: None,
            scores: Vec::new(),
            moved: false,
            crops: Vec::new(),
            crops_score: f32::NEG_INFINITY,
        }
    }

    fn top_score(&self) -> f32 {
        self.scores.iter().copied().fold(0.0, f32::max)
    }

    /// Adds what `track` saw.
    fn absorb(&mut self, track: &Track) {
        if self.last_detected.is_none_or(|t| track.last_detected >= t) {
            self.last_detected = Some(track.last_detected);
            self.last_bbox = track.bbox;
        }
        self.scores.extend(&track.scores);
        self.moved |= track.travelled;
        if track.top_score() > self.crops_score {
            self.crops = track.all_crops();
            self.crops_score = track.top_score();
        }
    }

    /// Starts the next part of a long visit at `now`: what was seen belongs to the part before.
    fn restart(&mut self, now: DateTime<Utc>) {
        self.started_at = now;
        self.last_detected = None;
        self.scores.clear();
        self.crops.clear();
        self.crops_score = f32::NEG_INFINITY;
    }

    fn ended(self, key: EventKey) -> EventUpdate {
        EventUpdate::Ended {
            key,
            ended_at: self.last_detected.unwrap_or(self.started_at),
            top_score: self.top_score(),
            median_score: median(&self.scores),
            crops: self.crops,
            moved: self.moved,
            became: None,
        }
    }
}

struct MotionEvent {
    id: u64,
    started_at: DateTime<Utc>,
    last_motion: DateTime<Utc>,
}

/// Where the largest warm spot was in each frame: its middle and the diagonal of its box.
#[derive(Default)]
struct WarmPath(Vec<(f32, f32, f32)>);

impl WarmPath {
    fn add(&mut self, b: &BBox) {
        self.0.push((
            (b.x1 + b.x2) / 2.0,
            (b.y1 + b.y2) / 2.0,
            b.width().hypot(b.height()),
        ));
    }

    /// How far it went, in diagonals of its box, and how far down the picture it was. A few
    /// frames in which another spot was the largest do not count, nor does the way there: the sun
    /// on two trunks makes the largest spot jump between them.
    fn travel_and_height(&self) -> (f32, f32) {
        let share = |path: &[(f32, f32, f32)], of: fn(&(f32, f32, f32)) -> f32, part: f32| {
            let mut v: Vec<f32> = path.iter().map(of).collect();
            v.sort_by(f32::total_cmp);
            let last = v.len().saturating_sub(1);
            v.get((last as f32 * part).round() as usize)
                .copied()
                .unwrap_or(0.0)
        };
        let size = share(&self.0, |p| p.2, 0.5).max(f32::EPSILON);
        let travel = self
            .0
            .chunk_by(|a, b| (b.0 - a.0).hypot(b.1 - a.1) <= WARM_JUMP * size)
            .filter(|leg| leg.len() >= WARM_LEG_FRAMES)
            .map(|leg| {
                let dx = share(leg, |p| p.0, 0.95) - share(leg, |p| p.0, 0.05);
                let dy = share(leg, |p| p.1, 0.95) - share(leg, |p| p.1, 0.05);
                dx.hypot(dy) / size
            })
            .fold(0.0, f32::max);
        (travel, share(&self.0, |p| p.1, 0.5))
    }
}

/// Per-camera event logic.
pub struct EventManager {
    camera_id: CameraId,
    labels: Vec<Label>,
    min_motion: chrono::Duration,
    cooldown: chrono::Duration,
    /// Open events of tracks, by the id of the track that started them (labels not in `labels`
    /// are never reported).
    visits: HashMap<u64, Visit>,
    /// Tracks that joined another track's event ([`EventManager::join`]): that track's id.
    joined: HashMap<u64, u64>,
    /// When a camera that shows the same place last saw something ([`EventManager::linked`]).
    linked_at: Option<DateTime<Utc>>,
    /// Longer events are ended and continued as new ones (`None`: no limit).
    max_event: Option<chrono::Duration>,
    /// Start of the current run of continuous motion without objects.
    motion_since: Option<DateTime<Utc>>,
    last_motion_seen: Option<DateTime<Utc>>,
    /// Frame with the most motion in the current run, for the snapshot.
    best_motion_frame: Option<(f32, Frame, BBox)>,
    active_motion: Option<MotionEvent>,
    /// A thermal camera (`warm_motion_only`): its motion is an animal, unless it is the sun or
    /// a person.
    warm: bool,
    warm_path: WarmPath,
    last_people: Option<DateTime<Utc>>,
    cooldown_until: Option<DateTime<Utc>>,
    next_motion_id: u64,
}

impl EventManager {
    /// `labels` are the camera's configured labels; others never produce events.
    pub fn new(camera_id: CameraId, labels: &[Label], motion: &MotionConfig) -> Self {
        let ms = |s: f32| chrono::Duration::milliseconds((s * 1000.0) as i64);
        Self {
            camera_id,
            labels: labels.to_vec(),
            min_motion: ms(motion.motion_event_min_seconds),
            cooldown: ms(motion.motion_event_cooldown_seconds),
            visits: HashMap::new(),
            joined: HashMap::new(),
            linked_at: None,
            max_event: None,
            motion_since: None,
            last_motion_seen: None,
            best_motion_frame: None,
            active_motion: None,
            warm: false,
            warm_path: WarmPath::default(),
            last_people: None,
            cooldown_until: None,
            next_motion_id: 1,
        }
    }

    /// Ends events after `max` and continues them as new events, so that no clip gets longer
    /// than that (clips are cut in memory-sized pieces and long clips are hard to watch).
    pub fn with_max_event_length(mut self, max: Option<chrono::Duration>) -> Self {
        self.max_event = max.filter(|m| *m > chrono::Duration::zero());
        self
    }

    fn too_long(&self, started_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        self.max_event.is_some_and(|max| now - started_at >= max)
    }

    fn key(&self, source: EventSource) -> EventKey {
        EventKey {
            camera_id: self.camera_id.clone(),
            source,
        }
    }

    /// Converts tracker events into event updates.
    pub fn on_track_events(&mut self, events: Vec<TrackEvent>) -> Vec<EventUpdate> {
        let mut out = Vec::new();
        for event in events {
            match event {
                TrackEvent::Confirmed(track) => {
                    if !self.labels.contains(&track.label) {
                        continue;
                    }
                    let Some(best) = track.best() else { continue };
                    if let Some(update) = self.join(&track) {
                        out.push(update);
                        continue;
                    }
                    self.visits.insert(track.id, Visit::new(&track));
                    out.push(EventUpdate::Started {
                        key: self.key(EventSource::Track(track.id)),
                        label: track.label,
                        raw_class: Some(track.raw_class.clone()),
                        started_at: track.first_seen,
                        score: track.top_score(),
                        snapshot: best.frame.clone(),
                        bbox: Some(best.bbox),
                    });
                }
                TrackEvent::Updated(track) => {
                    let id = self.visit_of(track.id);
                    let Some(visit) = self.visits.get(&id) else {
                        continue;
                    };
                    let now = track.last_detected;
                    let key = self.key(EventSource::Track(id));
                    if self.too_long(visit.started_at, now)
                        && let Some(best) = track.best()
                    {
                        // End this part and go on with a new event from here.
                        let mut ended = visit.clone();
                        ended.absorb(&track);
                        out.push(ended.ended(key.clone()));
                        out.push(EventUpdate::Started {
                            key,
                            label: track.label,
                            raw_class: Some(track.raw_class.clone()),
                            started_at: now,
                            score: track.top_score(),
                            snapshot: best.frame.clone(),
                            bbox: Some(track.bbox),
                        });
                        if let Some(visit) = self.visits.get_mut(&id) {
                            visit.restart(now);
                        }
                    } else {
                        out.push(EventUpdate::Updated {
                            key,
                            top_score: track.top_score().max(visit.top_score()),
                            best: track.best().cloned(),
                        });
                    }
                }
                TrackEvent::Ended(track) => {
                    let id = self.visit_of(track.id);
                    self.joined.remove(&track.id);
                    let Some(visit) = self.visits.get_mut(&id) else {
                        continue;
                    };
                    visit.open.retain(|&t| t != track.id);
                    visit.absorb(&track);
                    // The event goes on while any of its tracks is followed, or an animal is
                    // still seen by a linked camera (then `linked` ends it).
                    let waits = visit.label == Label::Animal
                        && self
                            .linked_at
                            .is_some_and(|t| visit.last_detected.is_some_and(|d| t > d));
                    if visit.open.is_empty()
                        && !waits
                        && let Some(visit) = self.visits.remove(&id)
                    {
                        out.push(visit.ended(self.key(EventSource::Track(id))));
                    }
                }
            }
        }
        out
    }

    /// The event a track belongs to, by the id of the track that started it.
    fn visit_of(&self, track: u64) -> u64 {
        self.joined.get(&track).copied().unwrap_or(track)
    }

    /// A track that found again an object whose event is still open joins that event, so the
    /// clip goes on to the new sighting instead of ending, and the sighting is not judged on
    /// its own: an animal that turns up half hidden behind a snow bank hardly moves, and alone
    /// it would be taken for a stump.
    fn join(&mut self, track: &Track) -> Option<EventUpdate> {
        let (id, elsewhere) = match track.refound {
            Some(refound) => (self.visit_of(refound.id), refound.elsewhere),
            // The tracker has given up on it, but its event is kept open by a linked camera.
            None => self
                .visits
                .iter()
                .filter(|(_, v)| v.open.is_empty() && v.label == track.label)
                .max_by_key(|(_, v)| v.last_detected)
                .map(|(id, v)| (*id, v.last_bbox.iou(&track.bbox) < SAME_SPOT_IOU))?,
        };
        let key = self.key(EventSource::Track(id));
        let visit = self.visits.get_mut(&id)?;
        visit.open.push(track.id);
        visit.moved |= elsewhere;
        self.joined.insert(track.id, id);
        tracing::debug!(
            event_track = id,
            track = track.id,
            "found again: same event"
        );
        Some(EventUpdate::Updated {
            key,
            top_score: track.top_score().max(visit.top_score()),
            best: track.best().cloned(),
        })
    }

    /// Call once per frame of a camera that is linked to another one showing the same place.
    /// `seen`: the other camera sees something there now. An animal's event stays open while it
    /// does, though this camera has lost the animal (a marten climbing a dark trunk), and lasts
    /// until the other camera saw it last.
    pub fn linked(&mut self, now: DateTime<Utc>, seen: bool) -> Vec<EventUpdate> {
        if seen {
            self.linked_at = Some(now);
            if let Some(motion) = &mut self.active_motion {
                motion.last_motion = now;
            }
        }
        let ms = chrono::Duration::milliseconds;
        let quiet = self.linked_at.is_none_or(|t| now - t > ms(LINKED_END_MS));
        let over: Vec<u64> = self
            .visits
            .iter()
            .filter(|(_, v)| {
                v.open.is_empty()
                    && (quiet
                        || self.too_long(v.started_at, now)
                        || v.last_detected.is_none_or(|t| now - t > ms(LINKED_MAX_MS)))
            })
            .map(|(id, _)| *id)
            .collect();
        over.into_iter()
            .filter_map(|id| self.end_waiting(id))
            .collect()
    }

    /// `true` while an animal's event is only kept open by a linked camera.
    pub fn waiting(&self) -> bool {
        self.visits.values().any(|v| v.open.is_empty())
    }

    /// Ends the events that only a linked camera keeps open (shutdown).
    pub fn end_all_waiting(&mut self) -> Vec<EventUpdate> {
        let ids: Vec<u64> = self
            .visits
            .iter()
            .filter(|(_, v)| v.open.is_empty())
            .map(|(id, _)| *id)
            .collect();
        ids.into_iter()
            .filter_map(|id| self.end_waiting(id))
            .collect()
    }

    fn end_waiting(&mut self, id: u64) -> Option<EventUpdate> {
        let mut visit = self.visits.remove(&id)?;
        visit.last_detected = visit.last_detected.max(self.linked_at);
        Some(visit.ended(self.key(EventSource::Track(id))))
    }

    /// The camera only reports warm motion, which is then an animal unless something speaks
    /// against it.
    pub fn with_warm_motion(mut self, warm: bool) -> Self {
        self.warm = warm;
        self
    }

    /// A person or a moving vehicle is in view at `now`, here or on the linked camera.
    pub fn people_seen(&mut self, now: DateTime<Utc>) {
        self.last_people = self.last_people.max(Some(now));
    }

    /// What the motion event that started at `started_at` was, and whether it moved.
    fn verdict(&mut self, started_at: DateTime<Utc>) -> (Option<Label>, bool) {
        let path = std::mem::take(&mut self.warm_path);
        let people = self
            .last_people
            .is_some_and(|t| t >= started_at - chrono::Duration::milliseconds(PEOPLE_NEAR_MS));
        if !self.warm || people || !self.labels.contains(&Label::Animal) {
            return (None, true);
        }
        let (travel, height) = path.travel_and_height();
        let moved = travel >= WARM_TRAVEL;
        (
            (moved || height >= WARM_GROUND).then_some(Label::Animal),
            moved,
        )
    }

    /// Handles the motion result of one frame. `objects_active` is true while the tracker has
    /// a confirmed track, in which case motion belongs to that object and makes no motion event.
    pub fn on_motion(
        &mut self,
        now: DateTime<Utc>,
        frame: &Frame,
        motion: &[BBox],
        objects_active: bool,
    ) -> Vec<EventUpdate> {
        let mut out = Vec::new();
        if !self.labels.contains(&Label::Motion) {
            return out;
        }
        let moving = !motion.is_empty();

        // An object took over: the motion is explained, so end any motion event.
        if objects_active {
            self.motion_since = None;
            self.best_motion_frame = None;
            out.extend(self.end_motion(now));
            return out;
        }

        if moving {
            if self
                .last_motion_seen
                .is_some_and(|last| now - last > chrono::Duration::milliseconds(MOTION_GAP_MS))
            {
                // A gap: this is a new run of motion.
                self.motion_since = None;
                self.best_motion_frame = None;
                if self.active_motion.is_none() {
                    self.warm_path = WarmPath::default();
                }
            }
            self.last_motion_seen = Some(now);
            if self.warm {
                self.warm_path.add(&motion[0]);
            }
            let area: f32 = motion.iter().map(BBox::area).sum();
            let union = motion.iter().skip(1).fold(motion[0], |acc, b| acc.union(b));
            if self
                .best_motion_frame
                .as_ref()
                .is_none_or(|(a, _, _)| area > *a)
            {
                self.best_motion_frame = Some((area, frame.clone(), union));
            }
            let since = *self.motion_since.get_or_insert(now);

            if let Some(active) = &mut self.active_motion {
                active.last_motion = now;
                let (id, started_at) = (active.id, active.started_at);
                if self.too_long(started_at, now) {
                    // End this part and go on with a new motion event, without a cooldown.
                    let (became, moved) = self.verdict(started_at);
                    out.push(EventUpdate::Ended {
                        key: self.key(EventSource::Motion(id)),
                        ended_at: now,
                        top_score: 0.0,
                        median_score: 0.0,
                        crops: Vec::new(),
                        moved,
                        became,
                    });
                    let id = self.next_motion_id;
                    self.next_motion_id += 1;
                    self.active_motion = Some(MotionEvent {
                        id,
                        started_at: now,
                        last_motion: now,
                    });
                    out.push(EventUpdate::Started {
                        key: self.key(EventSource::Motion(id)),
                        label: Label::Motion,
                        raw_class: self.motion_class(),
                        started_at: now,
                        score: 0.0,
                        snapshot: frame.clone(),
                        bbox: Some(union),
                    });
                }
            } else if now - since >= self.min_motion
                && self.cooldown_until.is_none_or(|until| now >= until)
                && let Some((_, snapshot, bbox)) = self.best_motion_frame.clone()
            {
                let id = self.next_motion_id;
                self.next_motion_id += 1;
                self.active_motion = Some(MotionEvent {
                    id,
                    started_at: since,
                    last_motion: now,
                });
                out.push(EventUpdate::Started {
                    key: self.key(EventSource::Motion(id)),
                    label: Label::Motion,
                    raw_class: self.motion_class(),
                    started_at: since,
                    score: 0.0,
                    snapshot,
                    bbox: Some(bbox),
                });
            }
        } else if self
            .active_motion
            .as_ref()
            .is_some_and(|m| now - m.last_motion > chrono::Duration::milliseconds(MOTION_END_MS))
        {
            out.extend(self.end_motion(now));
        }
        out
    }

    fn motion_class(&self) -> Option<String> {
        self.warm.then(|| WARM_CLASS.to_string())
    }

    /// Ends a running motion event (also used at shutdown).
    pub fn end_motion(&mut self, now: DateTime<Utc>) -> Option<EventUpdate> {
        let active = self.active_motion.take()?;
        let (became, moved) = self.verdict(active.started_at);
        self.motion_since = None;
        self.best_motion_frame = None;
        self.cooldown_until = Some(now + self.cooldown);
        Some(EventUpdate::Ended {
            key: self.key(EventSource::Motion(active.id)),
            ended_at: active.last_motion,
            top_score: 0.0,
            median_score: 0.0,
            crops: Vec::new(),
            moved,
            became,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::TimeZone;
    use zoologist_core::Detection;
    use zoologist_core::config::TrackingConfig;

    use super::*;
    use crate::tracker::Tracker;

    fn t(ms: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 18, 12, 0, 0).unwrap() + chrono::Duration::milliseconds(ms)
    }

    fn frame(ms: i64) -> Frame {
        Frame {
            camera_id: "cam".into(),
            seq: ms as u64,
            captured_at: t(ms),
            width: 2,
            height: 2,
            i420: Arc::new(vec![0; 6]),
        }
    }

    /// One simulated camera: motion and detections per frame, 200 ms apart.
    struct Sim {
        tracker: Tracker,
        events: EventManager,
        log: Vec<(i64, String)>,
        /// Every event that ended: when it was last seen, and whether it moved.
        ended: Vec<(DateTime<Utc>, bool)>,
    }

    impl Sim {
        fn new() -> Self {
            Self {
                tracker: Tracker::new(&TrackingConfig::default(), 3),
                events: EventManager::new("cam".into(), &Label::ALL, &MotionConfig::default()),
                log: Vec::new(),
                ended: Vec::new(),
            }
        }

        fn step(&mut self, ms: i64, motion: &[BBox], dets: &[Detection]) {
            let f = frame(ms);
            let track_events = self.tracker.update(t(ms), &f, dets);
            let mut updates = self.events.on_track_events(track_events);
            updates.extend(
                self.events
                    .on_motion(t(ms), &f, motion, self.tracker.has_confirmed()),
            );
            for u in updates {
                if let EventUpdate::Ended {
                    ended_at, moved, ..
                } = &u
                {
                    self.ended.push((*ended_at, *moved));
                }
                let name = match &u {
                    EventUpdate::Started { label, .. } => format!("start {label}"),
                    EventUpdate::Updated { .. } => continue,
                    EventUpdate::Ended { key, .. } => match key.source {
                        EventSource::Track(_) => "end track".into(),
                        EventSource::Motion(_) => "end motion".into(),
                    },
                };
                self.log.push((ms, name));
            }
        }

        fn names(&self) -> Vec<&str> {
            self.log.iter().map(|(_, n)| n.as_str()).collect()
        }
    }

    fn b(x: f32) -> BBox {
        BBox::new(x, 0.3, x + 0.15, 0.6)
    }

    fn person(x: f32) -> Detection {
        Detection {
            label: Label::Person,
            raw_class: "person".into(),
            score: 0.85,
            bbox: b(x),
        }
    }

    #[test]
    fn person_walking_through_is_one_person_event_and_no_motion_event() {
        let mut sim = Sim::new();
        for i in 0..30 {
            let x = i as f32 * 0.03;
            sim.step(i * 200, &[b(x)], &[person(x)]);
        }
        for i in 30..70 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(sim.names(), vec!["start person", "end track"]);
    }

    /// What a thermal camera makes of a warm spot of 0.05 by 0.05 whose middle is at `at(s)`,
    /// s seconds in, for 10 seconds. `people`: a person was seen this many seconds before.
    fn warm_spot(at: impl Fn(f32) -> (f32, f32), people: Option<i64>) -> (Option<Label>, bool) {
        let mut events = EventManager::new("cam".into(), &Label::ALL, &MotionConfig::default())
            .with_warm_motion(true);
        if let Some(before) = people {
            events.people_seen(t(-before * 1000));
        }
        let f = frame(0);
        let mut out = Vec::new();
        for i in 0..100i32 {
            let s = i as f32 / 5.0;
            let (x, y) = at(s);
            let spot = BBox {
                x1: x - 0.025,
                y1: y - 0.025,
                x2: x + 0.025,
                y2: y + 0.025,
            };
            let motion: &[BBox] = if s < 10.0 { &[spot] } else { &[] };
            out.extend(events.on_motion(t(i as i64 * 200), &f, motion, false));
        }
        assert!(
            matches!(&out[0], EventUpdate::Started { raw_class: Some(c), .. } if c == WARM_CLASS)
        );
        match out.last() {
            Some(EventUpdate::Ended { became, moved, .. }) => (*became, *moved),
            other => panic!("no end: {other:?}"),
        }
    }

    #[test]
    fn something_warm_that_moves_or_stands_on_the_ground_is_an_animal() {
        let animal = Some(Label::Animal);
        // Walks past; climbs a tree high up in the picture; stands and feeds.
        assert_eq!(warm_spot(|s| (0.2 + s * 0.05, 0.7), None), (animal, true));
        assert_eq!(warm_spot(|s| (0.2, 0.4 - s * 0.02), None), (animal, true));
        assert_eq!(warm_spot(|_| (0.2, 0.7), None), (animal, false));
        // The sun behind the trees, flickering a little and creeping on.
        let sun = |s: f32| (0.2 + s * 0.001 + (s * 9.0).sin() * 0.004, 0.2);
        assert_eq!(warm_spot(sun, None).0, None);
        // The sun on a trunk, below the middle of the picture.
        assert_eq!(warm_spot(|_| (0.56, 0.6), None).0, None);
        // The sun on two trunks: now one is the largest spot, now the other.
        let trunks = |s: f32| (if s as i32 % 4 < 2 { 0.15 } else { 0.56 }, 0.57);
        assert_eq!(warm_spot(trunks, None).0, None);
    }

    #[test]
    fn something_warm_near_a_person_is_no_animal() {
        let walks = |s: f32| (0.2 + s * 0.05, 0.7);
        assert_eq!(warm_spot(walks, Some(10)).0, None);
        assert_eq!(warm_spot(walks, Some(600)).0, Some(Label::Animal));
    }

    #[test]
    fn wind_makes_one_motion_event_then_the_cooldown_suppresses_the_next() {
        let mut sim = Sim::new();
        // 10 s of swaying branches, 10 s calm, 10 s of branches again (within the 120 s cooldown).
        for i in 0..50 {
            sim.step(i * 200, &[b(0.7)], &[]);
        }
        for i in 50..100 {
            sim.step(i * 200, &[], &[]);
        }
        for i in 100..150 {
            sim.step(i * 200, &[b(0.7)], &[]);
        }
        assert_eq!(sim.names(), vec!["start motion", "end motion"]);
        // Started once motion lasted 3 s; ended 5 s after it stopped.
        assert_eq!(sim.log[0].0, 3000);
        assert!(sim.log[1].0 >= 49 * 200 + 5000);
    }

    /// A person working in view for 25 s with a 10 s limit: three events back to back.
    #[test]
    fn a_long_visit_is_split_into_events_of_at_most_the_limit() {
        let mut sim = Sim::new();
        sim.events = EventManager::new("cam".into(), &Label::ALL, &MotionConfig::default())
            .with_max_event_length(Some(chrono::Duration::seconds(10)));
        for i in 0..125 {
            let x = 0.05 + i as f32 * 0.005; // walking slowly across
            sim.step(i * 200, &[b(x)], &[person(x)]);
        }
        for i in 125..170 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(
            sim.names(),
            vec![
                "start person",
                "end track",
                "start person",
                "end track",
                "start person",
                "end track"
            ]
        );
        // Each part ends and the next starts on the same frame.
        assert_eq!(sim.log[1].0, sim.log[2].0);
        assert_eq!(sim.log[3].0, sim.log[4].0);
        assert!(sim.log[2].0 - sim.log[0].0 <= 10_200, "{:?}", sim.log);
    }

    #[test]
    fn long_motion_is_split_without_a_cooldown_gap() {
        let mut sim = Sim::new();
        sim.events = EventManager::new("cam".into(), &Label::ALL, &MotionConfig::default())
            .with_max_event_length(Some(chrono::Duration::seconds(10)));
        for i in 0..110 {
            sim.step(i * 200, &[b(0.7)], &[]); // 22 s of swaying branches
        }
        for i in 110..150 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(
            sim.names(),
            vec![
                "start motion",
                "end motion",
                "start motion",
                "end motion",
                "start motion",
                "end motion"
            ]
        );
        // The first event started after 3 s of motion but counts from when motion began (0 s).
        assert_eq!((sim.log[0].0, sim.log[1].0), (3000, 10_000));
        assert_eq!(sim.log[2].0, 10_000);
    }

    #[test]
    fn brief_motion_is_ignored() {
        let mut sim = Sim::new();
        for i in 0..10 {
            sim.step(i * 200, &[b(0.2)], &[]); // 2 s < 3 s
        }
        for i in 10..60 {
            sim.step(i * 200, &[], &[]);
        }
        assert!(sim.names().is_empty());
    }

    #[test]
    fn animal_pausing_for_three_seconds_stays_one_event() {
        let mut sim = Sim::new();
        let deer = |x: f32| Detection {
            label: Label::Animal,
            raw_class: "animal".into(),
            score: 0.8,
            bbox: b(x),
        };
        for i in 0..10 {
            sim.step(i * 200, &[b(0.2)], &[deer(0.2)]);
        }
        // Stands still, the detector misses it for 3 s.
        for i in 10..25 {
            sim.step(i * 200, &[], &[]);
        }
        for i in 25..35 {
            sim.step(i * 200, &[b(0.2)], &[deer(0.2)]);
        }
        for i in 35..70 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(sim.names(), vec!["start animal", "end track"]);
    }

    fn animal(x: f32, y: f32) -> Detection {
        Detection {
            label: Label::Animal,
            raw_class: "animal".into(),
            score: 0.8,
            bbox: BBox::new(x, y, x + 0.04, y + 0.1),
        }
    }

    /// A marten stops on the snow for a second, goes behind a snow bank, and shows half of
    /// itself, hardly moving, a little higher up three seconds later: one event, which lasts
    /// until the second sighting and counts as moving, though neither sighting did.
    #[test]
    fn an_animal_found_again_elsewhere_while_its_event_is_open_stays_one_event() {
        let mut sim = Sim::new();
        for i in 0..5 {
            sim.step(i * 200, &[], &[animal(0.30, 0.83)]);
        }
        for i in 5..15 {
            sim.step(i * 200, &[], &[]);
        }
        for i in 15..20 {
            sim.step(i * 200, &[], &[animal(0.36, 0.72)]);
        }
        for i in 20..60 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(sim.names(), vec!["start animal", "end track"]);
        assert_eq!(sim.ended, vec![(t(19 * 200), true)]);
    }

    /// Two animals in view at the same time are two events: the second was not "found again".
    #[test]
    fn two_animals_seen_together_stay_two_events() {
        let mut sim = Sim::new();
        for i in 0..10 {
            let dets = if i < 3 {
                vec![animal(0.2, 0.5)]
            } else {
                vec![animal(0.2, 0.5), animal(0.7, 0.5)]
            };
            sim.step(i * 200, &[], &dets);
        }
        for i in 10..50 {
            sim.step(i * 200, &[], &[]);
        }
        assert_eq!(
            sim.names(),
            vec!["start animal", "start animal", "end track", "end track"]
        );
    }

    /// As `Sim::step` for a camera linked to one that shows the same place.
    fn linked_step(sim: &mut Sim, ms: i64, seen: bool, dets: &[Detection]) {
        sim.step(ms, &[], dets);
        for u in sim.events.linked(t(ms), seen) {
            if let EventUpdate::Ended {
                ended_at, moved, ..
            } = u
            {
                sim.ended.push((ended_at, moved));
                sim.log.push((ms, "end linked".into()));
            }
        }
    }

    /// The colour camera sees a marten for a second. The thermal camera sees it climb a tree
    /// until second 15, and then nothing. The event lasts until second 15, not second 1.
    #[test]
    fn a_linked_camera_keeps_an_animals_event_open_while_it_sees_something() {
        let mut sim = Sim::new();
        for i in 0..5 {
            linked_step(&mut sim, i * 200, false, &[animal(0.30, 0.83)]);
        }
        for i in 5..150 {
            linked_step(&mut sim, i * 200, (20..=75).contains(&i), &[]);
        }
        assert_eq!(sim.names(), vec!["start animal", "end linked"]);
        assert_eq!(sim.ended[0].0, t(15_000));
        assert!(sim.log[1].0 <= 20_400, "{:?}", sim.log);
    }

    /// The same, and at second 14 the marten runs across the snow in view of the colour camera,
    /// long after its tracker gave up: still one event, and it moved.
    #[test]
    fn an_animal_back_while_its_event_waits_joins_it() {
        let mut sim = Sim::new();
        for i in 0..5 {
            linked_step(&mut sim, i * 200, false, &[animal(0.30, 0.83)]);
        }
        for i in 5..70 {
            linked_step(&mut sim, i * 200, i >= 20, &[]);
        }
        for i in 70..75 {
            linked_step(&mut sim, i * 200, true, &[animal(0.60, 0.80)]);
        }
        for i in 75..150 {
            linked_step(&mut sim, i * 200, false, &[]);
        }
        assert_eq!(sim.names().len(), 2, "{:?}", sim.log);
        assert_eq!(sim.ended, vec![(t(74 * 200), true)]);
    }

    /// Something warm that never goes away does not keep the event open for ever.
    #[test]
    fn a_linked_camera_keeps_an_event_open_for_a_minute_at_most() {
        let mut sim = Sim::new();
        for i in 0..5 {
            linked_step(&mut sim, i * 200, true, &[animal(0.30, 0.83)]);
        }
        for i in 5..600 {
            linked_step(&mut sim, i * 200, true, &[]);
        }
        assert_eq!(sim.names(), vec!["start animal", "end linked"]);
        assert!((60_000..62_000).contains(&sim.log[1].0), "{:?}", sim.log);
    }

    /// A person's event ends as ever, whatever the other camera sees.
    #[test]
    fn only_animals_wait_for_the_linked_camera() {
        let mut sim = Sim::new();
        for i in 0..5 {
            linked_step(&mut sim, i * 200, true, &[person(0.3)]);
        }
        for i in 5..60 {
            linked_step(&mut sim, i * 200, true, &[]);
        }
        assert_eq!(sim.names(), vec!["start person", "end track"]);
    }

    #[test]
    fn labels_not_configured_for_the_camera_make_no_events() {
        let mut sim = Sim::new();
        sim.events = EventManager::new("cam".into(), &[Label::Animal], &MotionConfig::default());
        for i in 0..30 {
            sim.step(i * 200, &[b(0.1)], &[person(0.1)]);
        }
        for i in 30..70 {
            sim.step(i * 200, &[b(0.5)], &[]);
        }
        assert!(sim.names().is_empty());
    }
}
