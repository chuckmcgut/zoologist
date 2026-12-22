//! A second look at full resolution (`inference.sharp_look_seconds`).
//!
//! Zoologist analyses a camera's sub stream. On the owner's panorama camera that is 1536×432,
//! while the main stream is 7680×2160. At night a marten on the container was about 30 pixels
//! long in the sub stream and washed out by the infrared light: motion found it every time, the
//! detector never (0.35 at best). In the main stream it is 150 pixels long and the detector is
//! sure of it (0.75 to 0.83). So while motion goes on and the detector finds nothing it is sure
//! of, the area of the motion is cut out of a full-resolution picture and checked as well.
//!
//! Live, the picture is a Hub snapshot, which takes about 2 s; the camera's analysis goes on
//! meanwhile and uses the answer when it comes. `zoologist replay` takes the frame from the
//! main recording with ffmpeg and waits for it.

use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Instant;

use chrono::{DateTime, Utc};
use tokio::sync::oneshot;
use zoologist_core::yuv::PixelRect;
use zoologist_core::{BBox, Detection, Label};
use zoologist_vision::pool::{DetectJob, DetectorHandle};
use zoologist_vision::tracker::SharpDetection;

use crate::snapshots;

/// Returns a full-resolution JPEG of the camera's view at the given time.
pub type Fetch = Arc<dyn Fn(DateTime<Utc>) -> Option<Vec<u8>> + Send + Sync>;

/// Where a camera's full-resolution pictures come from.
#[derive(Clone)]
pub struct SharpLook {
    pub fetch: Fetch,
    /// Wait for each look before the next frame (recordings). Live cameras go on and use the
    /// answer when it comes.
    pub wait: bool,
}

/// Areas of motion checked per look, the largest first.
const MAX_AREAS: usize = 2;
/// The area checked around a motion box, as a multiple of the box.
const MARGIN: f32 = 1.5;
/// The smallest area checked, in pixels of the full-resolution picture. The marten was found in
/// 960×960 cut-outs; in 640 cut-outs an animal comes close to filling the picture.
const MIN_SIDE: f32 = 960.0;
/// Neighbouring tiles of a look at the whole picture share this much of their side.
const TILE_OVERLAP: f32 = 0.125;
/// An area is only checked if the detector sees it this much sharper than in the analysed
/// stream: large motion is already seen well there.
const MIN_GAIN: f32 = 1.5;
/// An animal found must cover at least this much of a motion box, or overlap it this much
/// (share of its own box): a stump beside the motion is not what moved.
const MIN_OVERLAP: f32 = 0.2;

/// One camera's looks, done on a helper thread.
pub struct Looker {
    requests: std_mpsc::SyncSender<Request>,
    answers: std_mpsc::Receiver<Vec<SharpDetection>>,
    wait: bool,
    pending: bool,
}

struct Request {
    at: DateTime<Utc>,
    motion: Vec<BBox>,
    /// Where animals being followed were last seen: checked first.
    animals: Vec<BBox>,
    analysed_width: u32,
    /// Look at the whole picture, in tiles, and take animals that do not move too.
    everywhere: bool,
}

impl Looker {
    /// Starts the helper thread. `background`: detector jobs wait behind the live cameras'.
    pub fn start(
        camera_id: &str,
        look: SharpLook,
        detector: DetectorHandle,
        model_size: u32,
        background: bool,
    ) -> std::io::Result<Looker> {
        let (requests, rx) = std_mpsc::sync_channel::<Request>(1);
        let (tx, answers) = std_mpsc::channel();
        let camera = camera_id.to_string();
        std::thread::Builder::new()
            .name(format!("look-{camera_id}"))
            .spawn(move || {
                for r in rx {
                    let started = Instant::now();
                    let found =
                        look_once(&camera, &look.fetch, &detector, model_size, background, &r);
                    let ms = started.elapsed().as_millis() as u64;
                    let at = r.at.format("%H:%M:%S%.3f");
                    if found.is_empty() {
                        tracing::debug!(camera = %camera, %at, ms, "sharp look: nothing");
                    } else {
                        let scores: Vec<String> = found
                            .iter()
                            .map(|f| {
                                let b = &f.detection.bbox;
                                format!(
                                    "{:.2} at {:.3},{:.3}-{:.3},{:.3}",
                                    f.detection.score, b.x1, b.y1, b.x2, b.y2
                                )
                            })
                            .collect();
                        tracing::info!(
                            camera = %camera,
                            %at,
                            ms,
                            scores = %scores.join(" "),
                            "sharp look found an animal"
                        );
                    }
                    if tx.send(found).is_err() {
                        return;
                    }
                }
            })?;
        Ok(Looker {
            requests,
            answers,
            wait: look.wait,
            pending: false,
        })
    }

    /// Asks for a look at the motion boxes of a frame taken at `at`, and first at `animals`,
    /// where animals being followed were last seen. `false` while the last look is not
    /// answered yet.
    pub fn ask(
        &mut self,
        at: DateTime<Utc>,
        motion: &[BBox],
        animals: Vec<BBox>,
        analysed_width: u32,
    ) -> bool {
        self.send(Request {
            at,
            motion: motion.to_vec(),
            animals,
            analysed_width,
            everywhere: false,
        })
    }

    /// Asks for a look at the whole picture, in tiles: for a battery camera's recording, where
    /// the camera's heat sensor saw something and the animal may be standing still.
    pub fn ask_everywhere(&mut self, at: DateTime<Utc>, analysed_width: u32) -> bool {
        self.send(Request {
            at,
            motion: Vec::new(),
            animals: Vec::new(),
            analysed_width,
            everywhere: true,
        })
    }

    fn send(&mut self, request: Request) -> bool {
        if self.pending {
            return false;
        }
        self.pending = self.requests.try_send(request).is_ok();
        self.pending
    }

    /// The animals the last look found, once it is done (with `wait`, as soon as it is).
    pub fn answer(&mut self) -> Option<Vec<SharpDetection>> {
        if !self.pending {
            return None;
        }
        let answer = if self.wait {
            self.answers.recv().ok()
        } else {
            self.answers.try_recv().ok()
        };
        if answer.is_some() {
            self.pending = false;
        }
        answer
    }
}

fn look_once(
    camera_id: &str,
    fetch: &Fetch,
    detector: &DetectorHandle,
    model_size: u32,
    background: bool,
    r: &Request,
) -> Vec<SharpDetection> {
    let Some(jpeg) = fetch(r.at) else {
        return Vec::new();
    };
    let image = match snapshots::decode(&jpeg) {
        Ok(image) => image,
        Err(e) => {
            tracing::warn!(camera = %camera_id, "sharp look: {e}");
            return Vec::new();
        }
    };
    let (w, h) = image.dimensions();
    let mut found: Vec<SharpDetection> = Vec::new();
    let checked = if r.everywhere {
        tiles(w, h, r.analysed_width, model_size)
    } else {
        areas(&r.animals, &r.motion, w, h, r.analysed_width, model_size)
    };
    tracing::trace!(camera = %camera_id, motion = ?r.motion, areas = ?checked, "sharp look areas");
    for area in checked {
        let Ok(area) = snapshots::cut(&image, area, camera_id, r.at) else {
            continue;
        };
        let (tx, rx) = oneshot::channel();
        let job = DetectJob {
            frame: area.frame.clone(),
            regions: vec![PixelRect {
                x: 0,
                y: 0,
                w: area.frame.width,
                h: area.frame.height,
            }],
            whole_picture: false,
            reply: tx,
        };
        if background {
            detector.submit_background(job);
        } else {
            detector.submit(job);
        }
        let Ok(result) = rx.blocking_recv() else {
            continue;
        };
        for d in result.detections {
            let bbox = area.outside(&d.bbox).clamp();
            // What moved, or an animal found before.
            let expected = r.everywhere
                || r.motion
                    .iter()
                    .chain(&r.animals)
                    .any(|m| overlaps(m, &bbox));
            if d.label != Label::Animal || !expected {
                continue;
            }
            // Tiles overlap: the same animal in two of them counts once.
            if let Some(same) = found
                .iter_mut()
                .find(|f| overlaps(&f.detection.bbox, &bbox))
            {
                if same.detection.score >= d.score {
                    continue;
                }
                *same = SharpDetection {
                    detection: Detection { bbox, ..d.clone() },
                    frame: area.frame.clone(),
                    bbox: d.bbox,
                };
                continue;
            }
            found.push(SharpDetection {
                detection: Detection { bbox, ..d.clone() },
                frame: area.frame.clone(),
                bbox: d.bbox,
            });
        }
    }
    found
}

/// Overlapping squares of [`MIN_SIDE`] that cover a `w × h` picture (normalised). None if the
/// detector would see hardly more in them than in the analysed stream.
fn tiles(w: u32, h: u32, analysed_width: u32, model_size: u32) -> Vec<BBox> {
    let (wf, hf) = (w as f32, h as f32);
    let side = MIN_SIDE.min(wf.min(hf));
    if wf / analysed_width.max(1) as f32 * model_size as f32 / side < MIN_GAIN {
        return Vec::new();
    }
    let starts = |long: f32| {
        let step = side - TILE_OVERLAP * side;
        let n = ((long - side) / step).ceil().max(0.0) as usize;
        (0..=n).map(move |i| (long - side) * i as f32 / n.max(1) as f32)
    };
    starts(hf)
        .flat_map(|y| starts(wf).map(move |x| (x, y)))
        .map(|(x, y)| BBox::new(x / wf, y / hf, (x + side) / wf, (y + side) / hf))
        .collect()
}

/// Whether an animal at `animal` may be what moved in `motion`.
fn overlaps(motion: &BBox, animal: &BBox) -> bool {
    let ix = (motion.x2.min(animal.x2) - motion.x1.max(animal.x1)).max(0.0);
    let iy = (motion.y2.min(animal.y2) - motion.y1.max(animal.y1)).max(0.0);
    let shared = ix * iy;
    shared > 0.0 && (shared >= MIN_OVERLAP * animal.area() || shared >= MIN_OVERLAP * motion.area())
}

/// The square areas (normalised) to check in a `w × h` picture, when the analysed stream is
/// `analysed_width` wide: around `animals` first, then around the motion boxes, the largest
/// first. Small boxes only: around a large one the detector would see no more than in the
/// analysed stream.
fn areas(
    animals: &[BBox],
    motion: &[BBox],
    w: u32,
    h: u32,
    analysed_width: u32,
    model_size: u32,
) -> Vec<BBox> {
    let (wf, hf) = (w as f32, h as f32);
    let scale = wf / analysed_width.max(1) as f32;
    let mut boxes: Vec<&BBox> = motion.iter().collect();
    boxes.sort_by(|a, b| b.area().total_cmp(&a.area()));
    let mut out: Vec<BBox> = Vec::new();
    for b in animals.iter().chain(boxes) {
        if out.len() >= MAX_AREAS {
            break;
        }
        let (cx, cy) = b.center();
        // Motion already inside an area is checked there.
        if out
            .iter()
            .any(|a| (a.x1..=a.x2).contains(&cx) && (a.y1..=a.y2).contains(&cy))
        {
            continue;
        }
        let longest = (b.width() * wf).max(b.height() * hf);
        let side = (longest * MARGIN).max(MIN_SIDE).min(wf.min(hf));
        if scale * model_size as f32 / side < MIN_GAIN {
            continue;
        }
        // A square around the motion, moved inside the picture.
        let x1 = (cx * wf - side / 2.0).clamp(0.0, wf - side);
        let y1 = (cy * hf - side / 2.0).clamp(0.0, hf - side);
        out.push(BBox::new(
            x1 / wf,
            y1 / hf,
            (x1 + side) / wf,
            (y1 + side) / hf,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The marten on the container: motion 60×130 px in the 1536×432 sub stream, low on the
    /// right. Around it, a 960 px square of the 7680×2160 snapshot is checked.
    #[test]
    fn small_motion_is_checked_in_a_square_around_it_at_full_resolution() {
        let marten = BBox::new(0.71, 0.70, 0.75, 1.0);
        let a = areas(&[], &[marten], 7680, 2160, 1536, 320);
        assert_eq!(a.len(), 1);
        let a = a[0];
        let (aw, ah) = (a.width() * 7680.0, a.height() * 2160.0);
        // 1.5 × the box's 648 px height, kept inside the picture.
        assert!(
            (aw - 972.0).abs() < 1.0 && (ah - 972.0).abs() < 1.0,
            "{aw}×{ah}"
        );
        assert!(a.y2 <= 1.0 + 1e-6 && a.x1 <= 0.71 && a.x2 >= 0.75, "{a:?}");
        let (cx, _) = a.center();
        assert!((cx - 0.73).abs() < 0.001, "{a:?}");
    }

    #[test]
    fn large_motion_and_motion_inside_an_area_are_not_checked_again() {
        // A person close by: 300×300 px of the sub stream is seen well enough there.
        let big = BBox::new(0.1, 0.1, 0.1 + 300.0 / 1536.0, 0.1 + 300.0 / 432.0);
        assert!(areas(&[], &[big], 7680, 2160, 1536, 320).is_empty());
        // Two bits of one animal's motion: one area. A third, elsewhere: a second area. A
        // fourth: no more than two.
        let parts = [
            BBox::new(0.50, 0.5, 0.52, 0.6),
            BBox::new(0.505, 0.52, 0.51, 0.55),
            BBox::new(0.20, 0.5, 0.21, 0.55),
            BBox::new(0.90, 0.5, 0.905, 0.55),
        ];
        let a = areas(&[], &parts, 7680, 2160, 1536, 320);
        assert_eq!(a.len(), 2, "{a:?}");
        // Where an animal was last seen comes first, even with larger motion elsewhere.
        let marten = BBox::new(0.85, 0.8, 0.87, 0.85);
        let a = areas(&[marten], &parts, 7680, 2160, 1536, 320);
        assert_eq!(a.len(), 2, "{a:?}");
        assert!(a[0].x1 < 0.85 && a[0].x2 > 0.87, "{a:?}");
        // The same camera's sub stream as its main stream: nothing is gained.
        assert!(areas(&[], &parts, 1536, 432, 1536, 320).is_empty());
    }

    #[test]
    fn tiles_cover_the_whole_picture_and_overlap() {
        let t = tiles(5120, 1440, 1536, 640);
        assert_eq!(t.len(), 12, "6 × 2");
        assert_eq!((t[0].x1, t[0].y1), (0.0, 0.0));
        let last = t[11];
        assert!((last.x2 - 1.0).abs() < 1e-5 && (last.y2 - 1.0).abs() < 1e-5);
        assert!(t[1].x1 < t[0].x2 && t[6].y1 < t[0].y2);
        assert_eq!(tiles(3840, 2160, 896, 640).len(), 15, "5 × 3");
        // The main stream is no sharper than the sub stream.
        assert!(tiles(1536, 432, 1536, 640).is_empty());
    }

    /// The battery cameras' recordings: a 640 detector, and main streams that are only 3.3 and
    /// 4.3 times as wide as the sub streams.
    #[test]
    fn a_larger_detector_checks_the_same_size_of_area() {
        let fox = BBox::new(0.50, 0.5, 0.52, 0.6);
        for (w, h, analysed) in [(5120, 1440, 1536), (3840, 2160, 896)] {
            let a = areas(&[], &[fox], w, h, analysed, 640);
            assert_eq!(a.len(), 1, "{w}×{h}");
            assert!((a[0].width() * w as f32 - 960.0).abs() < 1.0, "{a:?}");
        }
    }

    #[test]
    fn an_animal_must_be_where_the_motion_is() {
        let motion = BBox::new(0.5, 0.5, 0.6, 0.6);
        assert!(overlaps(&motion, &BBox::new(0.52, 0.52, 0.58, 0.62)));
        assert!(!overlaps(&motion, &BBox::new(0.7, 0.5, 0.8, 0.6)));
        // Grazing the corner of the motion is not enough.
        assert!(!overlaps(&motion, &BBox::new(0.59, 0.59, 0.8, 0.8)));
    }
}
