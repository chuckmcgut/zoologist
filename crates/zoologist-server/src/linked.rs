//! Two cameras that show the same place (`same_view_as`), such as the colour and the thermal
//! side of one hybrid camera.
//!
//! Each tells the other where it sees something: a camera with `warm_motion_only` reports its
//! motion (something warm moved), any other camera only the animals its detector found, since
//! ordinary motion is mostly branches and shadows. The other camera then points its detector at
//! that spot, and keeps an animal's event open for as long as the animal is seen there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use zoologist_core::config::{CameraKind, Config};
use zoologist_core::{BBox, Label};
use zoologist_vision::tracker::Tracker;

/// What the other camera saw counts for this long: the two streams are not in step.
const FRESH_MS: i64 = 1000;

/// What one camera sees.
#[derive(Default)]
struct View {
    /// Where it sees an animal or something warm.
    boxes: Option<(DateTime<Utc>, Vec<BBox>)>,
    /// When it last saw a person or a moving vehicle.
    people: Option<DateTime<Utc>>,
}

type Seen = Arc<Mutex<View>>;

/// Whether `tracker` follows a person or a moving vehicle, seen in the frame at `now`.
pub fn people(now: DateTime<Utc>, tracker: &Tracker) -> bool {
    tracker.tracks().iter().any(|t| {
        t.confirmed
            && t.last_detected == now
            && (t.label == Label::Person || (t.label == Label::Vehicle && t.travelled))
    })
}

/// One camera's end of a link.
#[derive(Clone)]
pub struct Link {
    /// What this camera sees, in its own picture.
    ours: Seen,
    /// What the other camera sees, in the other picture.
    theirs: Seen,
    /// Where the other picture lies in this one (it may reach beyond it).
    area: BBox,
    /// This camera only reports warm motion, so all its motion counts.
    warm: bool,
}

impl Link {
    /// Tells the other camera what this one sees at `now`.
    pub fn report(&self, now: DateTime<Utc>, motion: &[BBox], tracker: &Tracker) {
        let boxes: Vec<BBox> = if self.warm {
            motion.to_vec()
        } else {
            tracker
                .tracks()
                .iter()
                .filter(|t| {
                    t.label == Label::Animal && t.confirmed && !t.dormant && t.last_detected == now
                })
                .map(|t| t.bbox)
                .collect()
        };
        let people = people(now, tracker);
        if boxes.is_empty() && !people {
            return;
        }
        let mut ours = self.ours.lock().unwrap_or_else(|e| e.into_inner());
        if !boxes.is_empty() {
            ours.boxes = Some((now, boxes));
        }
        if people {
            ours.people = Some(now);
        }
    }

    /// When the other camera last saw a person or a moving vehicle.
    pub fn people_seen(&self) -> Option<DateTime<Utc>> {
        self.theirs.lock().unwrap_or_else(|e| e.into_inner()).people
    }

    /// Where the other camera sees something at `now`, in this camera's picture. Empty: nothing,
    /// or only outside this picture.
    pub fn seen(&self, now: DateTime<Utc>) -> Vec<BBox> {
        let theirs = self.theirs.lock().unwrap_or_else(|e| e.into_inner());
        let Some((at, boxes)) = theirs.boxes.as_ref() else {
            return Vec::new();
        };
        if (now - *at).num_milliseconds().abs() > FRESH_MS {
            return Vec::new();
        }
        boxes
            .iter()
            .map(|b| place(b, &self.area).clamp())
            .filter(|b| b.width() > 0.0 && b.height() > 0.0)
            .collect()
    }
}

/// `b`, given in a picture that lies at `area` of another picture, in that other picture.
fn place(b: &BBox, area: &BBox) -> BBox {
    BBox {
        x1: area.x1 + b.x1 * area.width(),
        y1: area.y1 + b.y1 * area.height(),
        x2: area.x1 + b.x2 * area.width(),
        y2: area.y1 + b.y2 * area.height(),
    }
}

/// Where the outer picture lies in the picture at `area` of it.
fn inverse(area: &BBox) -> BBox {
    let (w, h) = (area.width(), area.height());
    BBox {
        x1: -area.x1 / w,
        y1: -area.y1 / h,
        x2: (1.0 - area.x1) / w,
        y2: (1.0 - area.y1) / h,
    }
}

/// Both ends of every `same_view_as` link between enabled live cameras, by camera id.
pub fn links(config: &Config) -> HashMap<String, Link> {
    let live = |id: &str| {
        config
            .enabled_cameras()
            .find(|c| c.id == id && c.kind == CameraKind::Stream)
    };
    let mut out = HashMap::new();
    for camera in config.enabled_cameras() {
        let Some(other) = camera.same_view_as.as_deref().and_then(live) else {
            continue;
        };
        let [x1, y1, x2, y2] = camera.same_view_area.unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let area = BBox { x1, y1, x2, y2 };
        let (ours, theirs) = (Seen::default(), Seen::default());
        out.insert(
            other.id.clone(),
            Link {
                ours: theirs.clone(),
                theirs: ours.clone(),
                area: inverse(&area),
                warm: other.warm_motion_only,
            },
        );
        out.insert(
            camera.id.clone(),
            Link {
                ours,
                theirs,
                area,
                warm: camera.warm_motion_only,
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use zoologist_core::config::TrackingConfig;

    use super::*;

    fn pair() -> (Link, Link) {
        let (a, b) = (Seen::default(), Seen::default());
        let area = BBox::new(0.2, 0.1, 1.0, 0.9);
        let colour = Link {
            ours: a.clone(),
            theirs: b.clone(),
            area,
            warm: false,
        };
        let thermal = Link {
            ours: b,
            theirs: a,
            area: inverse(&area),
            warm: true,
        };
        (colour, thermal)
    }

    #[test]
    fn warm_motion_is_seen_in_the_right_place_for_a_second() {
        let (colour, thermal) = pair();
        let tracker = Tracker::new(&TrackingConfig::default(), 3);
        let now = Utc::now();
        thermal.report(now, &[BBox::new(0.5, 0.5, 0.75, 1.0)], &tracker);
        let seen = colour.seen(now + chrono::Duration::milliseconds(300));
        assert_eq!(seen.len(), 1);
        let b = seen[0];
        for (got, want) in [(b.x1, 0.6), (b.y1, 0.5), (b.x2, 0.8), (b.y2, 0.9)] {
            assert!((got - want).abs() < 1e-5, "{b:?}");
        }
        assert!(
            colour
                .seen(now + chrono::Duration::milliseconds(1500))
                .is_empty()
        );
        // Ordinary motion on the colour side says nothing: it may be a branch.
        colour.report(now, &[BBox::new(0.5, 0.5, 0.6, 0.6)], &tracker);
        assert!(thermal.seen(now).is_empty());
    }

    #[test]
    fn places_go_there_and_back_and_outside_is_nothing() {
        let (colour, thermal) = pair();
        let b = BBox::new(0.3, 0.4, 0.5, 0.6);
        let back = place(&place(&b, &thermal.area), &colour.area);
        assert!((back.x1 - b.x1).abs() < 1e-5 && (back.y2 - b.y2).abs() < 1e-5);
        // Left of what the thermal side shows.
        colour.ours.lock().unwrap().boxes = Some((Utc::now(), vec![BBox::new(0.0, 0.4, 0.1, 0.6)]));
        assert!(thermal.seen(Utc::now()).is_empty());
    }
}
