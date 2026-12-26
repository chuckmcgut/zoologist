# Decision log

One entry per non-obvious decision. Newest at the bottom. Format: Decision / Why / Alternatives rejected.

## 1. 2026-09-18: Pure-Rust dependencies, no `unsafe` in our code

- **Decision.** Every crate has `#![forbid(unsafe_code)]`. Dependencies must be Rust crates: no `*-sys`
  bindings to C/C++ libraries and nothing that compiles C with the `cc` crate. `scripts/check-pure-rust.sh`
  and the `cargo deny` ban list enforce this in CI. The check runs against the deployment target
  (`x86_64-unknown-linux-gnu`), so macOS-only OS bindings on a developer machine do not count.
  Two exceptions: `tract-linalg` may use `cc`, because it assembles tract's own hand-written SIMD kernels
  (assembly inside a Rust crate, not a C library, no FFI). The `ffmpeg` executable may run as a child process
  if the pure-Rust H.264 decoder fails the Phase 0 check.
- **Why.** Owner requirement: avoid `unsafe`, stay pure Rust where possible, and say so where that is not possible.
- **Rejected.** Banning every dependency that contains `unsafe` internally (impossible: std, tokio and
  every SIMD crate do). `ort`/ONNX Runtime by default (C++ via FFI; kept as an opt-in feature, plan Step 11.5).

## 2. 2026-09-18: redb instead of SQLite

- **Decision.** Events and segments live in `redb` tables with JSON values. Chart statistics are computed
  in Rust over a time-ordered index table.
- **Why.** SQLite is a C library. Event volume is small (thousands per day), so aggregating in Rust is cheap
  and simple.
- **Rejected.** `sqlx`/`rusqlite` with bundled SQLite (C). Turso/Limbo (a Rust SQLite rewrite, not stable yet).

## 3. 2026-09-18: Config parsed with `toml` directly, all problems reported at once

- **Decision.** `Config::load` uses `toml::from_str` with `deny_unknown_fields`, then `validate()` collects
  every problem into one list. No environment-variable overrides.
- **Why.** One file is easy to reason about. Reporting every mistake at once saves round trips when
  setting up many cameras. Typos in key names are caught instead of silently ignored.
- **Rejected.** The `config` crate with `ZOOLOGIST__*` env overrides (birdsong's approach). Not needed:
  the Docker setup mounts the config file.

## 4. 2026-09-18: Release profile keeps `panic = "unwind"`

- **Decision.** `lto = "fat"`, `codegen-units = 1`, `debug = "line-tables-only"`, and no `panic = "abort"`.
  `target-cpu` is not set globally.
- **Why.** With `unwind`, a panicking worker thread (decoder, detector) can be logged and restarted instead
  of stopping every camera, and the speed difference is negligible. Leaving `target-cpu` unset lets the
  binary start on a VM that hides AVX2 and print a helpful message. tract and fast_image_resize choose
  AVX2 kernels at runtime anyway.
- **Rejected.** `panic = "abort"` (the plan's first draft). A global `-C target-cpu=x86-64-v3` (kept as an
  optional Docker build argument).

## 5. 2026-09-18: YUV helpers live in `zoologist-core`; crops are resized per plane

- **Decision.** Colour conversion and cropping (`zoologist_core::yuv`) sit in the core crate, so the video,
  vision and server crates share them without depending on each other. `RgbCropper` crops and resizes the
  Y, U and V planes separately with fast_image_resize (single-channel SIMD), then converts only the small
  output to RGB.
- **Why.** Converting the region to RGB first and then resizing took 1.19 ms per 360→320 crop on an
  M-series core, over the plan's 1 ms budget. Resizing the planes first takes 0.30 ms.
- **Rejected.** Converting the whole frame to RGB once per frame (wasted work: most frames never reach
  the detector).

## 6. 2026-09-18: Phase 0 outcomes

- **Pending.** Filled in when the owner's VM and cameras are available: decoder choice (Step 0.4), detector
  and worker count (Step 0.3), camera transports (Step 0.5).

## 7. 2026-09-18: HTTP-FLV is read with a small `std::net` HTTP client

- **Decision.** `zoologist-video/src/http.rs` sends a plain HTTP/1.1 GET over `TcpStream` and
  handles chunked bodies itself (~150 lines, tested against a local server).
- **Why.** A live stream needs a timeout on each read, to detect a stalled camera within 10 s. ureq 3
  only offers whole-body timeouts, which cannot work for an endless stream.
- **Rejected.** ureq (no per-read timeout). hyper (much more code for the same result).

## 8. 2026-09-18: The pure-Rust H.264 decoder is the default (pending Phase 0 on real cameras)

- **Decision.** `video.decoder = "rust"` (`rusty_h264-decoder` 0.16, BSD-2, `forbid(unsafe_code)`) by default.
  The `ffmpeg` child-process decoder stays available as `decoder = "ffmpeg"`.
- **Why.** On the committed fixtures (Main and High profile with CABAC, 640×360), every frame decodes
  bit-exact against ffmpeg (Y-PSNR 99 dB = identical) at 0.3–0.5 ms per frame on an M-series core.
  Its README says High-profile 8×8 CABAC residuals are not supported yet, and camera content is harder
  than test patterns, so Step 0.4 must repeat this on the owner's captures before it is final.
- **Rejected.** Making ffmpeg the default before measuring.

## 9. 2026-09-18: No `-fflags nobuffer` for the ffmpeg decoder

- **Decision.** The ffmpeg decode command is `-flags low_delay -f h264 -i pipe:0 -f rawvideo -pix_fmt yuv420p pipe:1`.
- **Why.** Measured: with `-fflags nobuffer`, ffmpeg returned 40 of 100 frames from piped raw H.264.
  Without it, all 100.
- **Rejected.** The plan's original flags.

## 10. 2026-09-18: Capture format = Annex-B file + JSON index

- **Decision.** `zoologist capture` writes `x.h264` (Annex-B, SPS/PPS before each keyframe),
  `x.units.jsonl` (byte range, arrival time and timestamp per frame) and `x.info.json`.
- **Why.** Any tool (ffprobe, ffplay, the decoder comparison) can read the `.h264` file, and the
  index replays the stream with its real arrival timing for offline pipeline tests.
- **Rejected.** A custom binary format (not readable by other tools). MP4 (does not keep arrival times).

## 11. 2026-09-18: Recording time is anchored per stream session

- **Decision.** A sample's wall-clock time is `anchor_wall + (stream_ts − anchor_ts)`. The anchor is set at
  the first frame after (re)connecting, and reset only if this drifts more than 0.5 s from arrival time.
- **Why.** Anchoring each segment separately let network jitter open small gaps and overlaps between
  segments, and moved clip start times by a few milliseconds. Arrival times alone are jittery. Stream
  timestamps alone drift from the wall clock over days (camera clocks are not exact).
- **Rejected.** Arrival time per frame. One anchor for the whole run.

## 12. 2026-09-18: Hand-written MP4 writer and reader

- **Decision.** `mp4w.rs` (~300 lines) writes faststart MP4s and `mp4r.rs` reads sample tables. No MP4 crate.
- **Why.** We need one video track, a few boxes, and exact control of faststart and offsets. The reader
  has to accept Reolink Hub files, whose details we control by testing, not by trusting a crate. Checked
  against ffprobe and ffmpeg (pixel-identical decode) and in a browser.
- **Rejected.** `mp4`/`mp4-atom` crates (more surface than needed, and a writer tuned for fragmented output).

## 13. 2026-09-18: Default detector is MegaDetector v1000-sorrel at 320 px on motion crops

- **Decision.** `md_v1000_sorrel_320.onnx` (YOLO11s, classes animal/person/vehicle). `md_v1000_spruce_320`
  (YOLOv5s) is the fallback when the CPU cannot keep up.
- **Why.** On the test photos (docs/PERFORMANCE.md) the COCO models (YOLO11n, YOLO26n) miss or mislabel most
  wildlife ("horse" for a deer, nothing for a coyote or a night animal). Among MegaDetector models, sorrel's
  relative accuracy is 0.967 against spruce's 0.864, at half the speed (55 vs 29 ms on an M1 core).
  Larch is barely more accurate but 3× slower still. At 320 on a whole photo, small night animals are missed.
  At 640-equivalent pixel density they are found, and Zoologist's native-resolution motion crops provide that.
  The owner's own clips (Step 0.4/5.2) must confirm this choice.
- **Rejected.** COCO YOLO models (poor on wildlife). MegaDetector larch/cedar/redwood (too slow for a 15 W CPU).
  Note: the plan and STACKS earlier called MegaDetector "MIT". Only its Python package is. The v1000
  models' upstream inference code is GPL (YOLOv5/YOLOv9 variants) or AGPL (YOLO11 variants).

## 14. 2026-09-18: SpeciesNet "always_crop" v4.0.3a is the species model

- **Decision.** Export the `always_crop` SpeciesNet classifier to ONNX (NHWC 480×480, 2,498 labels) and ship its
  geofence file.
- **Why.** It classifies a crop around one animal, which is exactly what Zoologist has. On the test photos it is
  right every time (cat, coyote, white-tailed deer, red fox, wild turkey, and a ringtail in an infrared night
  shot that the photo's title called a deer). tract runs it at ~0.45 s per crop on an M1 core.
- **Rejected.** The "full_image" variant (expects whole camera-trap frames). BioCLIP (kept as an option).


## 15. 2026-09-19: Docker build with BuildKit cache mounts, data in a named volume by default

- **Decision.** The Dockerfile caches the cargo registry and `target/` with `RUN --mount=type=cache` instead of
  using `cargo-chef`. The runtime image is `distroless/cc-debian12:nonroot`, and `/data` is created in it,
  owned by uid 65532. Compose uses a named volume for `/data`, and `docs/PROXMOX.md` shows how to switch to
  a host directory on a separate disk.
- **Why.** Cache mounts need no extra tool and give the same incremental rebuilds on one machine. A named volume
  copies the image's `/data` ownership, so the first `docker compose up` works without a `chown`.
- **Rejected.** `cargo-chef` (one more tool to pin; its benefit is layer caching across machines, which a
  single home server does not need). A root container (not needed: the only write access is `/data`).

## 16. 2026-09-19: The janitor trims clips by day, motion first, and keeps pictures

- **Decision.** Over `clips_max_total_mb`, clips are deleted oldest local day first, and within a day motion
  events before person/vehicle/animal events. Only the clip goes; the snapshot and thumbnail stay (they are
  small). Segments that a pending clip may still need are never deleted.
- **Why.** Motion-only events are the least useful, but a busy motion day should not wipe out older animal
  clips. Keeping pictures means the event list and species table still show something for every event.

## 17. 2026-09-19: Battery cameras are imported per recording, and each recording is tidied

- **Decision.** The Hub importer analyses each finished recording (the H.264 sub stream) with the live cameras'
  code, at low priority. It keeps that file as the clip of every event found in it. Before the events are stored:
  - motion events are dropped when the recording also has an object event;
  - several tracks of one label become one event.
  An "animal" that SpeciesNet calls human or vehicle with more than 0.8 probability is relabelled
  (for every camera, not only Hub cameras).
- **Why.** On the owner's recordings (Home Hub Pro, dual-lens 1536×432 panoramas at ~14 fps), the first import
  gave 33 events for 17 recordings. Many were duplicates:
  - motion events ahead of track confirmation;
  - one car split into three tracks when it came close;
  - people that MegaDetector called "animal" on some frames.
  With these rules there are 24 events, and the ones checked by eye are right. A PIR trigger rarely shows two
  separate objects of the same kind.
- **Also.** For the first 2 s of a recording, the detector sees the whole frame in square tiles, because PIR clips
  start with the subject already in view. Detections from overlapping regions are merged when one box mostly
  contains the other, and when two labels cover the same place.
- **Rejected.** Streaming battery cameras (wakes them and drains the battery). Using the main recording as the
  clip (H.265 5120×1440 on the owner's cameras; browsers cannot play it).

## 18. 2026-09-19: Analyse frames up to 1536 wide (was 640)

- **Decision.** `video.analysis_max_width` (default 1536) replaces the fixed 640-pixel limit on analysis frames.
- **Why.** The owner's Hub cameras send 1536×432 panoramas and 896×512 frames. At 640
  wide, distant subjects shrink below what MegaDetector finds reliably, and species crops lose detail. The
  detector runs on crops around motion, so its cost barely depends on frame size. Re-importing a day of
  recordings changed two of them. A distant person that 640 called "animal" became a person. A parked trailer,
  previously too small to register, became a short false "animal" (0.68). Detector time stayed at about 77 ms
  mean, and nothing was dropped.
- **Trade-off.** Larger frames use more memory (about 1 MB per 1536×432 frame kept for snapshots and crops), and
  static objects are found more often. Motion masks or `tracking.min_event_score` handle those.

## 19. 2026-09-19: `decoder = "rust"` is confirmed on the owner's cameras (Step 0.4)

- **Decision.** Keep the pure-Rust decoder (`rusty_h264-decoder`) as the default. The Docker image needs no ffmpeg.
- **Why.** Every live stream of the owner's cameras decodes **bit-exactly** against ffmpeg: 100 % of frames and
  0 errors (docs/PERFORMANCE.md). That covers the Reolink stream through the Home Hub, and all four streams of
  the hybrid thermal camera, from 256×192 to 1280×720. It also covers a Home Hub battery recording. The slowest
  stream takes 8.2 ms per frame on an M1 core, which is within the plan's ≤ 15 ms per frame on the 5700U. The
  5700U figure still has to be measured (Step 11.4).
- **Not covered.** H.265 streams (the Hub's main recordings, the Reolink main stream) are never decoded:
  Zoologist analyses the H.264 sub streams and keeps H.264 clips.
- **Seen on the way.** The hybrid thermal camera sometimes starts an RTSP session in the middle of a fragmented
  frame ("FU-A has start bit unset"). The source reconnects within seconds: about once per stream in 20 minutes.

## 20. 2026-09-19: Parked objects end their event and start no new ones

- **Decision.** `tracking.stationary_seconds` (default 60) and `stationary_forget_minutes` (default 30). An object
  that has not moved (IoU ≥ 0.8 with where it stopped) for that long ends its event and keeps being followed
  silently. Its place is remembered, so finding it again starts no event until it really moves.
- **Why.** A truck parked next to a camera made 35 "vehicle" events in a day, all from the same box: the detector
  lost it for a few seconds, the track expired, and the next detection started a new event. With the rule, that
  camera made 0 events in the next 54 minutes. Parked objects also no longer count as "an object is active", so
  motion elsewhere still makes motion events.

## 21. 2026-09-19: SpeciesNet's non-animal classes are used together

- **Decision.** An "animal" event is relabelled when the classifier is sure it is not an animal: "human" plus
  "vehicle" above 0.8 give a person or vehicle event, and "blank" above 0.9 turns it into a motion event.
- **Why.** Real examples from the owner's cameras: sun glare through trees scored "blank" 97.7 %, and a person on
  a quad bike scored vehicle 71.7 % plus human 22.2 %. Neither passed the old rule (one class above 0.8), so both
  were stored as "unidentified animal". The threshold for "blank" is higher because a real animal in night
  infrared or heavy blur can also score as blank: a dark, blurry shape at blank 60 % stays an animal.

## 22. 2026-09-24: A vehicle is an event only once it really moves

- **Decision.** `tracking.min_movement` (default 0.2) and `require_movement` (default `["vehicle"]`). A vehicle
  track becomes an event only after its box has moved away from where it was first seen, for at least 0.6 s:
  - either the whole box shifted by 0.2 × its diagonal (both opposite edges moved the same way);
  - or it grew or shrank a lot with the same shape, its left and right edges moving apart (or together) about
    equally, which is driving towards or away from the camera.

  Edges on the picture's border are ignored. A parked object that wakes up has to move again in the same way.
  Animals and people are unaffected: a deer standing still is still an event.
- **Why.** Decision 20 was not enough. Parked vehicles close to a camera kept making events because the detector
  boxes them differently all the time: the windshield, the whole truck, the truck plus the vehicle beside it.
  Each new box looked like movement or like a new object. Measured with `zoologist replay` on the owner's saved
  clips (every vehicle event in them was checked by eye):
  - the Reolink camera, 31 clips: 41 vehicle events before, 1 after, which is the one real arrival;
  - the thermal camera's colour stream, 10 clips of a truck parked nose-on: 30 before, 2 after. The 2 come from a
    vehicle cut off by the picture's edge whose box jumps up and down.

  Checking only the box's centre removed about a third of them. Checking its edges removed nearly all.
- **Cost.** Motion events went up (13 → 25 on the Reolink camera): a parked vehicle no longer counts as "an object
  is active", so sun and shadows now make motion events there. Cameras facing trees may want `motion` removed from
  their labels.
- **Tool.** `zoologist replay --config C --camera ID [--min-movement X] CLIPS...` runs saved clips through a
  camera's analysis and prints the events. It reads only the clip files: it does not touch the database or run the
  janitor.

## 23. 2026-09-26: A stream used for detection and recording is opened once

- **Decision.** When a camera's `detect_url` and `record_url` are the same, Zoologist opens one connection and
  splits it. The recorder gets every frame. The analysis must never hold up the recording, so when it falls
  behind it skips frames up to the next keyframe, where a decoder can pick up again.
- **Why.** Two of the owner's cameras detect and record from the same stream (a Reolink sub stream at 1536×432,
  the hybrid camera's 1280×720 colour stream). Each was sent twice: double the network traffic and double the work
  for the camera. Some cameras also allow only a few clients.

## 24. 2026-09-26: Memory stays flat: clips are copied frame by frame, events are capped

- **Decision.**
  - Clips are written straight from the recording files, one frame at a time. The file's index is built from
    the segment indexes (sizes and times only), so a clip costs a few MB of memory however long it is.
  - `recording.max_event_minutes` (default 5) ends a longer event and continues it as a new one, so no clip is
    longer than that.
  - The Docker image sets `MALLOC_ARENA_MAX=2`.
  - redb's page cache is capped at 64 MB (its default is 1 GiB).
- **Why.** On the Proxmox VM the container grew to 6 GB and the VM had to be rebooted. The container used
  957 MB of its own memory 20 minutes after starting, and 1.7 GB after 25. The hybrid camera's colour stream was
  making motion events from wind in the trees, 41 in 4 hours, many 5–16 minutes long, with clips of 100–350 MB.
  Each clip was read into memory in full to be written. glibc keeps a memory pool per thread and rarely returns
  freed memory to the system, so with a dozen threads every large clip raised the container's memory for good.
- **Also.** That camera no longer makes motion events (its labels in the owner's config), like the Reolink
  camera before it.

## 25. 2026-09-26: A patched copy of the H.264 decoder, and the system allocator

- **Decision.**
  - `rusty_h264-decoder` 0.16.0 is used from `vendor/rusty_h264-decoder`, through `[patch.crates-io]`. It
    has a one-line fix for a memory leak (see `vendor/rusty_h264-decoder/PATCHED.md`). Remove the copy once
    upstream releases a fix.
  - The decoder's default `global-alloc` feature is turned off. That feature makes its `rusty_alloc` the
    allocator of the whole program. The program uses the system allocator now; the decoder's SIMD kernels
    (`asm`) stay on.
- **Why.**
  - The VM's container grew by about 110 MB a minute, to 4.6 GB of its own memory in 30 minutes. Only the
    hybrid camera's colour stream leaked: 1280×720, High profile, CABAC. Container and thermal stayed flat.
  - macOS's allocation logging traced it to one place: 851,179 live allocations after 100 s, all from
    `decode_slice_cabac_inner`. That path took a new box for every P macroblock without residual, which is
    most of a still scene. A later flush then parked each box in a reuse pool that this path never drew
    from, so the pool grew forever.
  - With the fix, memory stays flat on the same stream.
  - The decoder's own allocator took memory in 128 MB blocks and hid which code was allocating. Glibc's
    allocator also makes `MALLOC_ARENA_MAX` (decision 24) take effect.

## 26. 2026-09-28: An "animal" that never moves and cannot be named is motion

- **Decision.** The tracker records whether an object ever really moved (the same edge-based test as for
  vehicles, decision 22), for every label. When an animal event ends and the species classifier has no
  confident answer, an animal that never moved is stored as **motion**
  (`species.still_unnamed_as_motion`, on by default). Named animals are kept, moving or not (a bird on a
  branch). The event is relabelled, not deleted. `reclassify` applies the same rule, and also treats a
  clip in which a second look finds no animal as motion.
- **Why.**
  - The owner marked 15 of the Reolink camera's night-time "animals" as "nothing". They came from five
    spots, each giving exactly the same box every time: a stump, a dark bush, reflections by a tarp.
  - Re-analysing all 60 of that camera's "animal" clips found no animal in any of them. The classifier
    had no confident answer for 23, called 4 "blank", and the detector did not find the others again.
  - Replayed with the rule (`zoologist replay --species`), 35 of 37 animal events became motion.
  - The two left, and two "person" events, are insects flying close to the infrared light. They move,
    so this rule keeps them.
  - A walking fox, and the two crows the owner confirmed, stayed animals ("Red fox"; "Bird").
- **Limits.**
  - A real animal that stands still for its whole visit and cannot be named is stored as motion. It is
    still in the list, under Motion.
  - Crows at 86×48 pixels on a 1536×432 sub stream can only be named "Bird": the classifier's own
    candidates split between American crow and common raven.

## 27. 2026-09-29: A strict second opinion on people; insects need a camera fix

- **Decision.** Person events go to the species classifier too (`species.check_people`, on by default).
  Only "surely nothing there" changes them: "blank" of at least 0.95 and "human" under 0.02 makes the
  event motion. Any other answer leaves the person as it is.
- **Why so strict.** All 7 "person" events of the Reolink camera on the server were false: 5 insects
  flying through the infrared light, a gas cylinder and a jacket. But on 82 saved clips of real people
  (Reolink and hybrid colour camera), the classifier's averaged answer was up to 0.88 "blank" for a real
  person: a partial or blurred view, a person in infrared at night. So any threshold below 0.9 removes real
  people, and 0.95 keeps a margin. With it:
  - none of the 82 real people is touched;
  - the clearest insect (0.975 blank, 0.002 human) becomes motion;
  - a fainter insect (0.69 blank) and the gas cylinder (0.75 human) stay "person".
  Sharpness and brightness did not separate insects from people either: every infrared picture is soft.
- **Insects.** These are an infrared problem: a camera's own infrared lights attract insects and light
  them up right in front of the lens. The reliable fixes are outside Zoologist: an external infrared
  light away from the camera, or the camera's infrared off with some visible light.

## 28. 2026-09-30: Sharp views of animals from the main streams

- **Decision.** `species.snapshots` (on by default). The species classifier also gets views of each animal
  from the camera's main stream, which is H.265 and several times sharper:
  - **Live cameras behind a Reolink Home Hub** (the Reolink camera here). While an animal is in view, up to
    3 snapshots (`cmd=Snap`, `snapType=main`) are taken, 4 s apart, when the event starts and when its best
    view improves. These are 7680×2160 JPEGs, where the sub stream is 1536×432, and take about 2 s each.
    The area 2.5 × the animal's box is cut out, the detector finds the animal in it again, and that crop is
    voted with twice the weight. This is pure Rust: the Hub decodes its own stream.
  - **Battery cameras** (Hub recordings). When a recording has an animal, the main recording (H.265,
    5120×1440 or 3840×2160) is downloaded. ffmpeg takes the frames of the animal's best views, which are
    handled the same way. This needs ffmpeg, so there is a second image, `…-ffmpeg`. Without ffmpeg,
    animals are named from the sub stream as before.
- **Why.** Species names stayed coarse: a crow 86×48 px was "Bird", a deer "Cervidae family" (white-tailed
  deer 55 %). The resolution changes the owner made in the Reolink app only apply to the H.265 main
  streams; the H.264 sub streams keep a fixed size. The main snapshot shows exactly the sub stream's view
  (correlation 0.94, no offset), and text on a box 20 m away becomes readable. On the owner's deer
  recording, two sharp views from the main recording turned "Cervidae family" into "White-tailed deer".
- **Limits.** Battery cameras are never asked for snapshots, because that would wake them. Snapshots of a
  live camera take about 2 s, so a fast animal may have moved; the detector looks for it in an area 2.5 ×
  its box, and a snapshot without the animal is ignored.

## 29. 2026-10-01: Learn from the "Wrong" button: spots marked "nothing"

- **Decision.** `species.learn_from_marks` (on by default). When a person or animal event ends and the
  object never moved, its box is compared with the events of the same camera that someone marked as
  "nothing there". If the boxes overlap by half (IoU at least 0.5), the event is stored as motion and not
  checked further.
- **Why.** The same objects kept coming back as the same "person" or "animal", in exactly the same box:
  an upside-down blue camp chair (three times), a gas cylinder, a green electrical box. The owner marked
  them, but the marks taught Zoologist nothing. Of the Reolink camera's 67 remaining person and animal
  events, 41 overlap another "nothing" mark. 22 of those were marked themselves, and the other 19 are
  the night-time stump and dark-patch "animals" already known to be false.
- **Safety.** Only objects that never moved are affected: a person who walks to the chair's spot moved on
  the way. Only "nothing there" marks count; a mark saying "it was a person" does not. Marks are
  per camera.


## 30. 2026-10-02: A walk test: demoted events and vehicles on the road cameras

The owner drove in and walked past all five cameras. Two things were wrong.

- **Decision 1.** When a person or animal event turns out to be nothing (the classifier's second opinion,
  the still-and-unnamed rule, or a spot marked "nothing"), it becomes motion only on a camera whose
  `labels` include motion. On any other camera the event is removed, with its snapshot, thumbnail and
  clip, and the dashboard takes it out of the list (a `removed` message on the live stream).
- **Why.** The Container camera has no motion events, because sun and shadows move there all day. The
  label filter only ran when a track started, so the power meter (three times in three minutes) and a
  second, "animal" track of the owner standing by the truck still appeared as motion.
- **Limit.** "Name again" and the `reclassify` command still store such an event as motion: someone asked
  about that event, so it is not deleted under them. A Hub recording is not deleted either, because it is
  the clip of every event found in it.

- **Decision 2.** A camera can have its own `require_movement`, replacing `tracking.require_movement`.
  `require_movement = []` is for a camera that looks at a road where nothing parks.
- **Why.** Both battery cameras stored the truck as motion. On Garden Fork it drives straight at the
  camera and fills the picture within two seconds; on Garden Road the camera woke late and saw the truck
  for 0.6 s. The detector scored it 0.90 to 0.95 in both, and the movement rule rejected it. Replayed with
  the rule off for those cameras, both recordings give a vehicle event.
- **Not done.** Loosening the rule itself. The box of the owner's parked truck was logged growing sevenfold
  between two detections, as much as this truck's approach, so any looser rule brings the parked-truck
  events back on the cameras that face it.


## 31. 2026-10-07: A group that can only be one species here

Where the owner lives, every deer is a white-tailed deer, but the classifier often answered
"Odocoileus species" or "Cervidae family". The geofence was only used to reject an answer, never to
narrow one down.

- **Decision 1.** `species.narrow_to_local` (on by default). When the answer is a genus, and the geofence
  leaves one species of that genus at the station, that species is reported. A species the geofence
  rejects is narrowed the same way within its genus before it is rolled up: a "mule deer" in New York is
  a white-tailed deer, where it used to become "Cervidae family".
- **Why only a genus.** The classifier knows about 2,000 species, not all of them. Counted with the real
  files for New York, the rule at family level would turn the hummingbird family into Anna's hummingbird
  and the parrot family into the budgerigar, because those are the only local species the classifier has
  heard of. Within a genus this is rarer, and for mammals the answers checked out (red fox,
  black bear, raccoon, red squirrel, woodchuck). It still goes wrong for a few birds: "Icterus species"
  becomes Bullock's oriole, because the classifier does not know the Baltimore oriole.
- **Decision 2.** `species.assume`, a list of group → species, for what the first rule cannot know. With
  `assume = { cervidae = "white-tailed deer" }`, an answer of the deer family, or of a genus in it, is
  reported as a white-tailed deer. The nearest group wins, and `assume` goes before the first rule. A
  name the classifier does not know, or a species outside its group, stops the classifier from loading
  with a message.
- **Why.** New York's geofence leaves two deer (white-tailed deer and moose), so the deer family
  cannot be narrowed without the owner saying which one they mean.
- **Safety.** Neither rule touches a species the classifier is sure of and the geofence accepts: a moose
  scoring 0.9 is still a moose. The stored score and the five candidates are the classifier's own, so the
  event's details still show what it really saw.
- **Limit.** Events already stored keep their names until they are named again ("Name again" or the
  `reclassify` command).


## 32. 2026-10-08: Animal counts for other programs

- **Decision.** Two routes, `GET /animals/recent` and `GET /animals/daily`, give the animals seen and how
  often: names, counts and times. They leave out people, vehicles and motion, and also cameras, event ids,
  scores, pictures and clips.
- **Why.** The owner's home dashboard should show which animals came by. `/stats/species` is made for
  Zoologist's own dashboard: it carries an event id for the "play best clip" button, and `/events` carries
  everything. A route that cannot give away more than names and counts is safe to pass on to a public page.
- **Shape.** The same as Birdsong's `stats/recent` and `stats/daily`, which that dashboard already reads.
  Animals without a name are counted in `unidentified`, not listed as a species.
- **Wrong marks.** They correct these counts: an "animal" marked as nothing or as a person is left out, and
  a species typed in with the mark replaces the classifier's. `/stats/species` still ignores marks.
- **Limit.** The counts are events, not animals: one deer that passes three cameras is counted three times.


## 33. 2026-10-09: Keep the sharp view of an animal

- **Problem.** The sharp, full-resolution views an animal is named from were thrown away after naming.
  The dashboard showed only the small sub stream, so a named animal could not be checked by eye: a
  coyote at dawn was a blur, and whether it was a wolf could only be settled by fetching the main
  recording from the Hub by hand.
- **Decision.** The best sharp view (the area around the animal, at the main stream's resolution) is
  kept with the event as `sharp/<date>/<id>.jpg`, served at `GET /events/{id}/sharp.jpg` and shown in
  the event viewer above the snapshot. It is removed with the event's other pictures.
- **Limits.** Only where sharp views exist (`species.snapshots`, cameras behind a Hub) and only when
  the detector finds the animal again in the sharp picture. Events stored earlier get none.

## 34. 2026-10-09: The full-resolution recording, straight from the Hub

- **Problem.** A battery camera's stored clip is the sub stream (1536×432 on the owner's cameras). The
  Hub also holds the main recording (H.265, 5120×1440), and the owner's browsers (Safari, Arc) play
  H.265.
- **Decision.** `GET /events/{id}/main.mp4` fetches the main recording from the Hub when it is asked
  for, and the event viewer has a "Full resolution" button for battery cameras. Nothing is converted.
- **Why not store it.** It is about five times the size of the sub clip, and most events are never
  watched. Fetching one took 2 s for a 14 s recording on the owner's Hub.
- **Why not pass it through.** Browsers ask for byte ranges of a video (Safari will not play without
  them), and the Hub's download cannot give them. So the file is kept in `tmp/main/` for an hour and
  served from there.
- **Limits.** Only while the Hub still has the recording, and only in browsers that play H.265; the
  viewer says so and goes back to the stored clip. Not for live cameras on a Hub: the Hub records those
  in hour-long files, far too large to fetch for one event.

## 35. 2026-10-09: Deleting an event

- **Decision.** `DELETE /events/{id}`, a "Delete" button in the event viewer and a × on each tile of the
  event list. The event goes for good, with its pictures and its clip.
- **Asking first.** The button must be clicked twice: the first click arms it for 5 seconds ("Really
  delete?"). The browser's own confirm box was used at first and did not appear for the owner, so the
  delete silently did nothing.
- **Shared recordings.** One Hub recording is the clip of every event found in it, so it stays until
  the last of them is deleted.
- **Not while it happens.** An event that has not ended is refused: the writer still updates it.
- **Other web pages.** Cross-origin requests are allowed for `GET` only, so another page cannot delete
  events through the owner's browser.

## 36. 2026-10-09: The live view at full resolution

- **Problem.** A camera whose main stream is H.265 is recorded and shown from its sub stream. The
  owner's browsers play H.265, and the live view refused it.
- **Decision.** The live view has a "Full resolution" button for a camera whose live picture is not
  its main stream. `GET /cameras/{id}/live.mp4?full=1` opens the main stream for that viewer and
  closes it when they leave. It is passed on as it comes, not decoded, recorded or analysed.
- **Which stream.** `full_url`, or for a Reolink address ending in `_sub` the same address with
  `_main`. A camera that already shows its main stream gets no button.
- **Why not record the main stream.** 11 Mbit/s around the clock for the owner's panorama camera,
  for a picture that is looked at now and then.
- **Sideways.** That camera sends its main stream as 2160×7680, turned a quarter. The page turns a
  stream that is taller than wide by 270° (`full_rotate` overrides this).
- **Limits.** At most two such streams at once, each its own connection to the camera or Hub. retina's
  `h265` feature is on for this; it is Rust only.

## 37. 2026-10-09: A quieter dashboard

- **Problem.** The page asked for every number on its own: a deleted event meant nine requests, and
  an idle page made about 48 a minute. The owner's connection to the server was cut after bursts of
  requests (a port blocked for about 15 minutes, apparently by the router between the two networks).
- **Decision.** `GET /stats/overview` answers with the label, species and hourly counts and each
  camera's events of today in one go; the page draws all its charts from it. A delete is now the
  delete and one such request, shared by deletes within 5 seconds.
- **Less polling.** The status line takes "events today" from that answer. A battery camera's picture
  comes with live events, and is asked for once a minute. Live camera pictures are reloaded every
  20 s, not 10. A page in a hidden tab asks for nothing and catches up when it is shown again.
- **Why still a reload after a delete.** Counting in the page would be one request less, and would
  drift from the server when two people use it.
- **Not shown.** That the requests were what got the port blocked: this takes most of them away.

## 38. 2026-10-09: A thermal camera only sees warm things move

- **Problem.** The thermal camera made motion events all night from branches moving. On a thermal
  picture the owner only cares about what is warm: a person, a vehicle, an animal.
- **Decision.** `warm_motion_only = true` on a camera: a changed pixel only counts as motion when
  it is warm now. It applies to motion events and to waking the detector.
- **What is warm.** The camera colours its picture from dark blue and purple (cold) over red and
  orange to yellow and white (hot). Brightness does not tell these apart (purple and red are
  equally dark), colour does: measured on the camera's own scale, V − U is below 0 on the cold
  third, 85 to 140 from red to yellow, and falls again only where the picture is nearly white.
  Warm is V − U of 40 or more, or a luma of 200 or more.
- **Limits.** The camera spreads its colours over the temperatures in view, so "warm" means warm
  for this scene, not a temperature: leaves in the sun are orange and still count. Tried on colours
  from the camera's scale; not yet on a night of real footage.

## 39. 2026-10-12: Watching a battery camera live

- **Problem.** Battery cameras only showed their imported recordings. The owner wanted to click
  one and watch it, as with the other cameras.
- **Found.** The Reolink Hub serves its battery cameras over RTSP like any other channel
  (`h264Preview_NN_sub` and `_main`). Opening the stream wakes the camera; video came after 3 to
  10 seconds.
- **Decision.** `GET /cameras/{id}/live.mp4` on a `hub_clips` camera opens that stream for the
  viewer and closes it when they leave, the way the full-resolution live view does. `?full=1`
  gives the main stream. Nothing is recorded or analysed: the Hub's own recordings stay the source
  of events.
- **Battery.** The camera is awake for as long as someone watches. The server ends the stream after
  two minutes, and the page offers "Watch again" where it reconnects for other cameras.
- **Address.** Made from the Hub's `url`, user and password, port 554. No setting for it yet.

## 40. 2026-10-12: Wind, a larger detector for recordings, and showing the masks

- **Wind.** One camera had motion in 90 to 99 % of its frames for a night and a day (3 days of
  the per-minute statistics), then almost none: weather, not a spot to mask. Each of those frames
  went to the detector, which found nothing. Now, after 15 detector runs in a row that find nothing,
  a live camera's frames go to it once a second (`inference.idle_motion_seconds`) until it finds
  something or the motion has stopped for 10 seconds. An animal walking into the wind-blown view
  is found at most a second later. Measured on 20 seconds of endless empty motion: 88 runs become
  about 30.
- **Not done.** A mask for that camera: on a calm day there is nothing to see, and only two hours
  of recordings are kept. The spot can be found on the next windy day.
- **Recordings at 640.** 37 recordings of the two battery cameras were replayed with the detector
  at 320 and at 640. One camera (animals close, 35 recordings): the same animals, and one "animal"
  at 320 in a picture with only sun glare that 640 did not report. The other (a deer small on a
  hillside, 50 seconds): 320 held it for 3 seconds and called the rest motion, 640 followed it to
  the end. 640 took 4 times as long.
- **Decision.** `detector` on a `[[reolink_hubs]]` entry names the model for its recordings; it
  gets one worker. Live cameras keep `inference.detector`. Off unless set.
- **Masks.** `/cameras` gives each camera's `motion_mask`, and the live view of a camera that has
  one has a "Masked zones" tab that draws them over the live picture.

## 41. 2026-10-20: The "Wrong" marks are a test suite: `corpus` and `eval`

- **Problem.** Most releases since 0.1.3 tuned detection: wind, thermal cameras, parked vehicles, the
  second opinion on people, marked spots. Each change was checked by replaying a few clips by eye, so a
  fix for one camera could quietly break another. Meanwhile the dashboard held 53 events marked wrong,
  many with what was really there, and the janitor would have deleted their clips in time.
- **Decision.**
  - The janitor never deletes the clip or pictures of a marked event (they still count towards
    `clips_max_total_mb`). Taking the mark back makes them ordinary again.
  - `zoologist corpus --server URL DIR` copies every marked event (JSON and clip) and a sample of
    unmarked ones (default 100, spread over cameras and labels, at least a day old) over the HTTP API.
    It never opens the database, so it runs on another computer while Zoologist keeps running.
    Running it again adds new marks and refreshes changed ones; the sample stays.
  - `zoologist eval --config C DIR` replays every clip with the same analysis the Hub importer and
    `replay` use (one shared `ClipAnalyser`), including the species classifier, and scores it. A mark
    "nothing there" passes when no person, vehicle or animal is found; a corrected label when it is
    found and the wrong one is not; a corrected species when an animal is named loosely the same
    ("deer" matches "white-tailed deer"). An unmarked event passes when it is found as it was.
    `--save` keeps the results; `--baseline` lists what got better or worse, and fails if anything
    got worse.
- **Marked spots.** `species.learn_from_marks` is applied from the corpus's own "nothing" marks, but
  never an event's own mark (as in the writer), so a chair marked three times counts as caught on
  the third only if the other two marks cover it.
- **Not the same as live.** A clip starts a few seconds before its event, so the motion detector
  warms up on less footage; sharp views from full-resolution snapshots are not available. The
  scores are for comparing settings with each other, not a promise about the live cameras.
- **Speed.** Clips are analysed side by side (one per core, at most `inference.queue_capacity`),
  with as many detector and species workers as cores. Each clip waits for its own jobs, so the
  queues never drop one and the results do not depend on the number of workers. 153 clips took
  318 s on the M1 Max (one at a time: over 40 minutes), and two runs gave identical results.
- **First run** (0.1.16 settings from the VM, 53 marked and 100 unmarked events): 43 of 53 marks are
  now right, mostly "nothing there" on the Reolink camera (chair, power meter, stumps). Still wrong:
  people who are also called animals in the same clip (5, on the colour and Reolink cameras), a
  vehicle also called an animal, a deer and a bird on a battery camera that became motion, a person
  next to a deer there, and one "nothing" that is still an animal. 86 of 100
  unmarked events came out the same; most of the 14 others are deer and people on the Reolink
  camera found as nothing in the clip, worth a look on their own.

## 42. 2026-10-20: A small ffmpeg in the `-ffmpeg` image

- **Problem.** The `-ffmpeg` image was Debian with Debian's ffmpeg: 218 MB compressed, of which
  175 MB was ffmpeg and its libraries (codecs, X11, audio, network) that Zoologist never uses. The
  pure-Rust image is 24 MB.
- **Decision.** ffmpeg 7.1.1 is built from source in its own stage with `--disable-everything` and
  only the parts Zoologist asks for: file and pipe protocols, the MOV/MP4, H.264 and HEVC demuxers
  and parsers, the H.264 and HEVC decoders, the MJPEG and raw video encoders, the image2pipe and
  raw video muxers, and the scale/format filters for the pixel format change. No GPL or non-free
  parts (LGPL). The binary is 4.7 MB and needs only libc and libm, so the `-ffmpeg` image is now the
  distroless image plus that one file: no shell, uid 65532, as the default image.
- **Checked** in the distroless base on the VM: a frame of a Hub battery camera's 5120×1440 H.265
  main recording at 1.5 s came out as a JPEG, and the 100-frame H.264 test stream piped through
  the decoder gave exactly 100 frames of 640×360.
- **Source.** The GitHub archive of the `n7.1.1` tag, checked against its SHA-256 (ffmpeg.org timed
  out from the build machines).

## 43. 2026-10-27: A vehicle that waited starts its event when it drives off

- **Problem.** The colour camera made vehicle events of 72, 53, 36 and 21 minutes in one week, with
  clips of over 1 GB each: 4.2 GB of the 5 GB of clips in the last 300 events. A vehicle already
  standing in view is followed but is not an event until it moves (decision 22), and the parked rule
  (decision 20) only ends events, so it never applied. When the vehicle finally drove off, its event
  was dated from when it was first seen, and the clip held the whole wait. The 5-minute limit then
  cut it off at the next update, so it showed as one very long event followed by the real one.
- **Decision.** When a vehicle's movement is confirmed and it had stood there for longer than
  `tracking.stationary_seconds` before it began to move, its event starts when it began to move.
  A vehicle that drives in keeps the moment it was first seen.
- **Checked** with `eval` on the 153 test cases and the VM's 0.1.17 config: the same as 0.1.16
  (43 of 53 marks right, 86 of 100 unmarked events unchanged), nothing worse. The test clips are
  short, so the cases do not show the gain; the unit test does.

## 44. 2026-12-13: Finding and naming more animals in Hub recordings

- **Problem.** Animals on the battery cameras were sometimes filed as motion. MegaDetector gives an
  empty, evenly lit road an "animal" box as big as the picture, with scores above 0.9. That box
  swallowed the real one when overlapping boxes were merged, or beat it as the bigger view, so
  SpeciesNet was shown an empty road and said "nothing there". A red fox in plain view was lost
  this way. `eval` never showed it because it did not merge a recording's tracks as the importer does.
  Also, after the first 2 seconds, motion all over a panorama was looked at only as one shrunken
  picture, in which a distant deer is too small to find.
- **Decision.**
  - An "animal" box covering more than 75 % of a camera's picture is dropped before boxes are merged.
    None of the last 500 events' real animals covered more than 60 %. A cut-out around an animal
    (the sharp second look) is exempt, as are vehicles and people.
  - When a recording's tracks are merged, those that moved go before those that did not, and only
    their pictures vote on the species.
  - When motion covers a whole panorama in a recording, the tiles are looked at as well.
  - A picture's quality also counts how crisp it is, not only its score and size (all cameras).
  - `eval` and `replay` merge a recording's tracks like the importer.
- **Tried and dropped.** Six pictures per recording instead of three: one more of 132 right on top of
  the crispness change, within the noise, for twice the species work.
- **Checked** with `eval`, old against new:
  - 132 recent recordings: 118 came out as expected before, 125 now. Most of the gain is deer that
    were unnamed or motion. One deer lost its name.
  - 180 corpus cases, all cameras: 150 before, 151 now. The RTSP and thermal cameras pass and fail
    exactly the same cases. `eval` now ignores hyphens in names ("White Tailed Deer"); no case of
    the old run failed for that alone.
  - 4 animals known to be missed: 1 found before, 2 now. A fox leaving at the edge and ears against
    the lens are still filed as motion.
  - Two cases count as failures but are right: both were down as "nothing", and a deer stands in each.
- **Cost.** Analysing a recording takes about twice as long. It runs at low priority behind the live
  cameras, which do no extra detector work.

## 45. 2026-12-16: A sharp look at small motion on live Hub cameras

- **Problem.** A marten visited the container three times one night (Reolink showed it) and Zoologist
  made no event. Motion found it every time and the right spot went to the detector. But in the
  1536×432 sub stream the marten is about 30 pixels long and washed out by the infrared light, and
  the detector gave 0.35 at most, in a few frames. In the 7680×2160 main stream it is 150 pixels
  long and the detector is sure of it (0.75 to 0.88).
- **Decision.** `inference.sharp_look_seconds` (3 by default, 0 turns it off). On a live camera
  behind a Reolink Home Hub, while motion has gone on for half a second and the detector has found
  nothing it is sure of (below `min_event_score`), a full-resolution snapshot is taken every 3 s
  (every 1.5 s while looks find an animal). Square areas around the motion are cut out of it,
  at least 3 detector inputs wide (960 pixels for the 320 detector), and only where the detector sees
  the motion at least 1.5 times sharper than in the sub stream, so large motion is not looked at
  again. At most 2 areas per look; where an animal being followed was last seen comes first.
  - An animal found there counts only if its box overlaps the motion, and it counts as two
    detections: two looks, or one look and one sub-stream detection, can make an event.
  - Looks seconds apart may match a track whose box only touches the new one (a marten turning has
    an overlap of 0.26, below the usual 0.3).
  - The event's pictures still come from the sub stream. The sharp views go to the species
    classifier with the other crops, and the best is kept as the event's close-up.
  - Live, the snapshot takes about 2 s and the camera's analysis goes on meanwhile. `replay
    --main <file> --main-offset <s>` takes the frames from the main recording instead.
- **Checked** on the Hub's recording of that night (18:49 to 19:49), with `replay --main`:
  - Before: no event. Now: three American marten events, for two of the three visits (one visit is
    split in two). The other visit was found in 2 of 6 looks, at 0.81 and 0.38, and makes no event;
    the marten sits overexposed under the floodlight.
  - 54 looks in the hour, all during those minutes.
- **Checked for false alarms** on the busiest night hour of the last two days (Dec 15, 23:07 to
  midnight, motion most of the time): 297 looks, one weak "animal" (0.42) at the picture's edge,
  no event, as before.
- **Cost.** A look is one Hub snapshot, one JPEG decode of 7680×2160 and one or two detector runs:
  about half a second of one core. The busy hour above needed 297, about 2.5 minutes of one core.
- **Tool.** `hub-test --at "2026-12-10 19:30:35"` lists the Hub's recordings around that time and
  downloads the sub- and main-stream files that cover it, for `replay --main`.

## 46. 2026-12-18: An animal found again joins its open event

- **Problem.** A marten crossed the snow in front of the NC200 for a second, went over a snow bank and
  showed half of itself behind an object on top of it. The tracker lost it and, 2 s later, started a
  new track in the new spot. That made two events. The first clip ended 5 s after the first
  sighting, while the marten was still there. The second sighting hardly moved, and SpeciesNet took
  the half-hidden marten for a bird (0.49). So it was taken for a stump ("still, unnamed animal") and
  deleted. The thermal side showed the marten climbing a pine and running off afterwards.
- **Decision.** When a track is confirmed while a track of the same label is lost but not yet ended
  (last seen before the new one was first seen, and not since), it is the same object found again.
  It joins that track's event instead of starting one:
  - the event ends when its last track ends, so the clip goes on to the last sighting;
  - it counts as moving if the new track turned up somewhere else (boxes overlap less than
    `tracking.iou_match`), even if neither track moved on its own;
  - the animal is named from the views of the track the detector was surest of. Averaging the
    half-hidden "bird" in with the clear "American marten" (0.79) left the marten unnamed.
- Two animals in view at the same time stay two events: the first was not lost.
- **Checked** on that clip with `replay --species`. Before: an American marten for 1.0 s, and a
  "motion (still, unnamed animal)" for 0.8 s. Now: one American marten event for 4.0 s. The clip
  runs 3 s longer, to 5 s after the marten was last seen behind the bank.

## 47. 2026-12-21: Two cameras that show the same place help each other

- **Problem.** The marten of decision 46 climbed a pine and ran off across the snow. The thermal side
  of the NC200 saw that, but the colour side had lost it and its clip was over. The thermal event
  started late: up in the tree the marten was too small to count as motion.
- **Decision.**
  - `same_view_as = "<camera>"` links two live cameras (set on one of them, works both ways).
    `same_view_area` says where the other picture lies in this one.
  - A `warm_motion_only` camera tells the other where it sees motion. Any other camera only tells
    where its detector follows an animal, since its motion is mostly branches and shadows.
  - The other camera's detector looks at that spot, and an animal's event stays open until 5 s after
    the linked camera last saw something, at most a minute after the camera's own last sighting. An
    animal found again meanwhile joins the event. Events of people and vehicles end as before.
  - `motion_contour_area` sets the smallest motion for one camera. The thermal side uses 0.0005
    instead of 0.002.
- **The view** was measured from trees both sides show: the thermal picture covers x 0.165 to 1.0 and
  y 0.11 to 0.86 of the colour picture.
- **Checked** by running the whole program on both clips of that visit, lined up in time (the colour
  picture frozen after its clip ends). Colour event: 0.8 s before, 17 s now, its clip 27 s instead of
  11 s. The thermal event starts 9.5 s earlier.
- **Checked for false motion** on 67 minutes of thermal recording (a winter evening): one frame with
  motion at either size. Not checked on a sunny day, when sun-warmed branches could count.

## 48. 2026-12-21: A second look at Hub recordings in which nothing was found

- **Problem.** Sharp looks (decision 45) only served live cameras. A battery camera's recording was
  analysed in its sub stream, and an animal too small there was filed as motion.
- **Decision.** When a recording holds no person, vehicle or animal, its main stream is downloaded and
  looked at with the Hub's detector: the whole picture in 960 pixel tiles every 4 s, since the camera's
  heat sensor saw something that may stand still, and once a second where something moves or an animal
  was found. The usual rules decide what becomes an event. `sharp_look_seconds = 0` turns it off.
- The smallest area checked is now 960 pixels whatever the detector's size. Counted in detector inputs
  it was 1920 for the 640 detector, which is no sharper than the sub stream.
- **Checked** with `replay --main`:
  - A deer recording with its sub stream blurred until nothing was found in it: the deer is followed for
    17 s and named.
  - 11 recordings without an animal in them (night, and sun and shadows on snow): no animal event. A
    stump is found at full resolution, and filed as motion for not moving.
  - Still missed: a deer behind a snow bank with its head hidden. The detector does not know it at any
    size.
- **Checked** with `eval`: 151 of 180 cases right before and after, with the settings of decision 47 as
  well. One thermal case has a motion event more.
- **Cost.** One more download. Both passes together take 20 to 60 s on the M1 for a recording without an
  animal, up to 2 minutes with one, behind the live cameras.
- **Tool.** `hub-test --at` with `--channel` also fetches old recordings of a camera that is offline.

## 49. 2026-12-23: No pause between motion events on a thermal camera

- **Problem.** A deer walked past a thermal camera 50 s after another animal. The camera saw it for half
  a minute and made no event: after a motion event, new motion is ignored for
  `motion_event_cooldown_seconds` (120). Another time the pause hid the rest of a deer's visit.
- **Decision.** A `warm_motion_only` camera has no pause. It is meant for wind in branches, which do not
  count there.
- **Checked** with `replay` on that footage: the second deer is now followed.
- **The link of decision 47 works.** The colour side counted no motion for that deer. It found it only
  because the thermal side pointed its detector there.

## 50. 2026-12-23: What is warm and moves is an animal

- **Problem.** A small or distant animal on a thermal camera is a few warm pixels. The detector does not
  know it, so it was filed as motion, between the sun and the wind. At night that camera is the only one
  that sees anything.
- **Decision.** When a motion event of a `warm_motion_only` camera ends, it becomes an animal if its
  largest warm spot
  - moved by at least half the diagonal of its own box, or
  - was in the lower half of the picture, where an animal may stand and feed.

  It stays motion if this camera or the linked one saw a person or a moving vehicle during it or in the
  20 s before.
- **Why these limits.** 156 thermal clips of one month were looked at by eye. What was not an animal was
  the sun behind the trees (it stays high in the picture and drifts by at most 0.4 of its box), people
  and vehicles.
- **Checked** with `replay` on those clips: all 105 with an animal give an animal event, none with only
  the sun does. The people and vehicles are told apart by what the detectors saw at the time: 20 s
  catches all 10, and hides one deer that was taken for a person for a second.
- **Limit.** Ground that flickers in hot summer sun has not been seen yet. Marking such an event as wrong
  ("nothing") files the next ones at that spot as motion (`learn_from_marks`).
- Such an event has the class `warm`, no score and no species.

## 51. 2026-12-23: One visit, one entry

- **Problem.** One deer in front of two linked cameras gave up to four entries in the list.
- **Decision.** The page shows events as one entry when they are at one place (one camera, or two linked
  with `same_view_as`), at most a minute apart, and at least one is an animal. The entry shows the
  named event, else the one the detector saw. The viewer has a button for each clip.
- The events are stored as before: marks, deletion, counts and the API work per event. People and
  vehicles are never joined.

## 52. 2026-12-23: Live cameras keep the small detector

- **Question.** Would the 640 detector find more on a live camera, as it does in Hub recordings?
- **Checked** with `eval` on the 27 cases of one 1280x720 live camera: 19 right with the 320 detector, 15
  with the 640 one. It added people where there were none, lost two animals or vehicles, and still did not
  find a deer 40 pixels wide.
- **Decision.** No setting for it. The live pipeline already cuts out the area with motion, so the small
  detector sees a small animal at full size.

## 53. 2026-12-23: More pictures do not name more animals

- **Question.** Animals that are found but not named are mostly small or blurred. Would more pictures of
  each, or a more careful answer, help?
- **Checked** with `eval` on 191 cases:
  - 6 pictures per animal instead of 3 (`max_crops_per_event`): the same answers in every case.
  - a "probably" name for an animal that moved, leaving out the class "blank": no animal was named that
    was not before; two clips of people got a "mammal".
- **Decision.** Neither. The limit is the number of pixels, not the number of pictures.

## 54. 2026-12-24: Newer ffmpeg, and a container with fewer rights

- **ffmpeg 7.1.6** replaces 7.1.1 in the `-ffmpeg` image (decision 42): the 7.1 branch, with its fixes since
  March 2025. Same source and build options, checked against its SHA-256.
- **The container** in `docker-compose.yml` has a read-only system, no Linux capabilities, no way to gain
  new privileges and at most 512 processes and threads. Only `/data` can be written, and a small `/tmp`
  in memory.
- **Packages** were updated to their newest compatible versions. Not taken, as they are breaking versions:
  redb 5 (the database), h264-reader 0.10, aes 0.9 and cfb-mode 0.9.

## 55. 2026-12-26: The sun on a tree trunk is no animal

- **Problem.** On a freezing, sunny morning the trunks were the warmest thing a thermal camera saw. They
  stand just below the middle of the picture, so each cloud that passed made an "animal" (decision 50).
- **Decision.**
  - Something warm that stays in place is an animal from 0.64 of the way down the picture, not from half.
  - When the largest warm spot jumps by more than the diagonal of its box from one frame to the next,
    another spot became the largest. Movement is measured between such jumps, not across them: the sun on
    two trunks had counted as an animal going back and forth.
- **Why 0.64.** In the 105 animal clips of decision 50 the warm spot was at 0.66 or lower; the trunks are at
  0.55 to 0.60.
- **Checked** with `replay` on the thermal test clips and the new ones: every animal is still found, the
  three trunk clips long enough to replay are motion.
- **Limit.** The numbers fit one camera's view. An animal that stands still higher up is filed as motion
  unless the detector knows it. Ground warmed by the sun, low in the picture, still counts as an animal:
  mark it as wrong ("nothing") there.
