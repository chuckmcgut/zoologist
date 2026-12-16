//! Command-line interface definition.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Watches cameras and detects people, vehicles, animals (with species) and motion.
#[derive(Debug, Parser)]
#[command(name = "zoologist", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Default config location inside the Docker image.
const DEFAULT_CONFIG: &str = "/config/zoologist.toml";

/// Every subcommand. Most are filled in by later steps of `IMPLEMENTATION_PLAN.md`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the detection pipeline, recorder and web server.
    Run {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Analyse `file://` sources as fast as possible and exit when they end (offline tests).
        #[arg(long)]
        fast_files: bool,
        /// Start even if the CPU lacks AVX2/FMA (detection will be several times slower).
        #[arg(long)]
        allow_slow_cpu: bool,
    },
    /// Parse and validate a config file, then print a summary.
    CheckConfig {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Save a camera stream's raw H.264 for offline tests and decoder checks (plan Step 0.4).
    /// Writes `<out>/<camera>-<stream>.h264` plus `.units.jsonl` and `.info.json`.
    Capture {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        #[arg(long)]
        camera: String,
        /// Which stream: `detect` (substream) or `record` (main stream).
        #[arg(long, default_value = "detect")]
        stream: StreamArg,
        #[arg(long, default_value_t = 30)]
        seconds: u64,
        #[arg(long, default_value = "tools/fixtures/owner")]
        out: PathBuf,
    },
    /// Connect to one camera for a few seconds, decode its substream and report what it sends
    /// (plan Step 2.4). Writes `probe_<camera>.jpg`.
    Probe {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        #[arg(long)]
        camera: String,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Run the object detector on photos: prints detections as JSON and writes `<photo>.det.jpg`
    /// with the boxes drawn (plan Step 4.2).
    Detect {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Key of a `[models.*]` section; default: `inference.detector`.
        #[arg(long)]
        model: Option<String>,
        images: Vec<PathBuf>,
    },
    /// Run the species classifier on photos of one animal (ideally cropped to it) and print the
    /// top 5 plus the final answer after geofence and roll-up rules (plan Step 8.2).
    Classify {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        images: Vec<PathBuf>,
    },
    /// Measure detector speed with 1..N parallel workers (plan Steps 0.3 and 4.2).
    Bench {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Key of a `[models.*]` section; default: `inference.detector`.
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value_t = 30)]
        iterations: usize,
        /// Worker counts to try, e.g. `1,2,3,4`.
        #[arg(long, value_delimiter = ',', default_values_t = [1, 2, 3, 4])]
        threads: Vec<usize>,
    },
    /// Run one retention pass now (plan Step 11.1). `zoologist run` does this every 10 minutes.
    Janitor {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Only list what would be deleted.
        #[arg(long)]
        dry_run: bool,
    },
    /// Log in to a Reolink Hub, list its cameras and today's recordings, and download the newest
    /// one (plan Step 7.2). Saves the Hub's answers, without the token, to `--out`.
    HubTest {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Instead: list every recording within 10 minutes of this station-local time
        /// ("2026-12-10 19:30:35") and download the files that cover it (sub and main stream).
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        hub: String,
        #[arg(long, default_value = "tools/fixtures/owner/hub")]
        out: PathBuf,
        /// Only list, do not download.
        #[arg(long)]
        no_download: bool,
        /// Only this Hub channel (0-based).
        #[arg(long)]
        channel: Option<u8>,
        /// Also search this many days before today.
        #[arg(long, default_value_t = 0)]
        days: u32,
        /// Only take a main- and a sub-stream snapshot of this channel and save them to `--out`.
        #[arg(long)]
        snap: Option<u8>,
    },
    /// List an ONVIF camera's streams: each profile's codec, resolution, frame rate, bitrate and
    /// RTSP address, and the resolutions its encoder allows. Asks for the password (hidden) unless
    /// ONVIF_PASSWORD is set; the password is never printed.
    Onvif {
        /// Device service address, or just `host:port` (e.g. `192.168.1.40:9520`).
        url: String,
        #[arg(long, default_value = "admin")]
        user: String,
    },
    /// Run saved clips through a camera's analysis and print the events each one produces, to
    /// measure settings on real footage (e.g. with and without `--min-movement`).
    Replay {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        #[arg(long)]
        camera: String,
        /// Override `tracking.min_movement` (0 turns the rule off).
        #[arg(long)]
        min_movement: Option<f32>,
        /// Also name the animals, and apply `species.still_unnamed_as_motion`.
        #[arg(long)]
        species: bool,
        /// One clip: the same recording's main stream (any codec ffmpeg reads). A live camera
        /// behind a Hub takes its sharp looks at small motion from it, as from Hub snapshots;
        /// with --species, animals are also named from its sharper frames, as the Hub importer
        /// does.
        #[arg(long)]
        main: Option<PathBuf>,
        /// Where the clip starts in the --main recording, in seconds (negative when the main
        /// recording starts later).
        #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
        main_offset: f64,
        clips: Vec<PathBuf>,
    },
    /// Copy the events marked as wrong (and a sample of unmarked ones) from a running Zoologist
    /// into a folder of test cases for `eval`: each event's JSON and its clip. Run it again to
    /// add new marks; what is there stays.
    Corpus {
        /// The running Zoologist.
        #[arg(long, default_value = "http://127.0.0.1:8090")]
        server: String,
        /// Unmarked events to keep in the folder, as a check that what was right stays right.
        #[arg(long, default_value_t = 100)]
        unmarked: usize,
        /// The unmarked sample is taken from this many of the newest events.
        #[arg(long, default_value_t = 5000)]
        scan: usize,
        dir: PathBuf,
    },
    /// Replay the clips of a `corpus` folder with this config and score the result: marked
    /// events fixed or still wrong, unmarked events found the same or differently.
    Eval {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Only this camera (repeat for several).
        #[arg(long = "camera")]
        cameras: Vec<String>,
        /// Labels only: skip the species classifier (faster, but not what the pipeline does).
        #[arg(long)]
        no_species: bool,
        /// Save the results (JSON), to compare a later run with.
        #[arg(long)]
        save: Option<PathBuf>,
        /// Results saved by an earlier run: list what changed, and fail if any case got worse.
        #[arg(long)]
        baseline: Option<PathBuf>,
        dir: PathBuf,
    },
    /// Delete events of the given cameras and labels from before a date, with their clips and
    /// pictures. Lists what it would delete unless `--yes` is given. Stop Zoologist first.
    Prune {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Camera id (repeat for several).
        #[arg(long = "camera", required = true)]
        cameras: Vec<String>,
        /// person, vehicle, animal or motion (repeat for several).
        #[arg(long = "label", required = true)]
        labels: Vec<String>,
        /// Only events from before this local date (YYYY-MM-DD).
        #[arg(long)]
        before: chrono::NaiveDate,
        /// Really delete (otherwise only list).
        #[arg(long)]
        yes: bool,
    },
    /// Name the animals of stored events again from their clips (e.g. events stored while the
    /// species model was missing). Prints the answers; stores them with `--yes`. Works whether
    /// Zoologist is running or not.
    Reclassify {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Only this camera (repeat for several; default: all).
        #[arg(long = "camera")]
        cameras: Vec<String>,
        /// Only events from this local date on (YYYY-MM-DD).
        #[arg(long)]
        since: Option<chrono::NaiveDate>,
        /// Also events that already have a species.
        #[arg(long)]
        all: bool,
        /// Store the answers (otherwise only print them).
        #[arg(long)]
        yes: bool,
        /// The running Zoologist to ask when its database is in use (default:
        /// http://127.0.0.1:<port from the config>).
        #[arg(long)]
        server: Option<String>,
    },
    /// Insert fake events so the UI can be checked without cameras (plan Step 10.2).
    /// Refuses to touch a database that already has events.
    SeedDemo {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Where the demo pictures and the fox clip come from.
        #[arg(long, default_value = "tools/fixtures")]
        fixtures: PathBuf,
    },
    /// Exit 0 if the local server answers its health endpoint (Docker HEALTHCHECK).
    Healthcheck {
        #[arg(long, default_value = "http://127.0.0.1:8090/api/v1/health")]
        url: String,
    },
}

/// A camera's stream, as named on the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StreamArg {
    Detect,
    Record,
}
