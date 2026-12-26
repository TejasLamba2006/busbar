//! Default Video Bridge runtime: strictly local, array-argument ffmpeg/ffprobe
//! against a temporary copy of the uploaded bytes (never a shell string).
//! Every output is byte-capped; the duration cap is enforced by the probe
//! before any extraction work.

use std::{path::Path, process::Stdio, sync::LazyLock, time::Duration};

use base64::Engine;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command};

pub(crate) const MAX_DURATION_SECONDS: f64 = 600.0;
pub(crate) const SUBTITLE_DEADLINE: Duration = Duration::from_secs(10);
const FRAME_MAX_BYTES: usize = 4 << 20;
const FRAMES_TOTAL_MAX_BYTES: usize = 23 << 20;
const MAX_DIMENSION: u64 = 8_192;
const MAX_PIXELS: u64 = 33_554_432;
const AUDIO_MAX_BYTES: usize = 25 << 20;
const AUDIO_SAMPLE_RATE_HZ: u32 = 16_000;
const AUDIO_CHANNELS: u32 = 1;
const SUBTITLE_MAX_STREAMS: usize = 2;
const SUBTITLE_MAX_BYTES: usize = 256 << 10;
const SUBTITLE_CODECS: [&str; 3] = ["mov_text", "subrip", "webvtt"];

static PTS_TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"pts_time:([0-9]+(?:\.[0-9]*)?|\.[0-9]+)").expect("static regex"));

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExtractError {
    DurationExceeded,
    RuntimeUnavailable(String),
    Failed(String),
}

fn failed(message: impl Into<String>) -> ExtractError {
    ExtractError::Failed(message.into())
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrameResult {
    pub data_uri: String,
    pub timestamp_seconds: f64,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FocusWindow {
    pub start_seconds: f64,
    pub end_seconds: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SamplingMeta {
    pub candidate_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_window: Option<FocusWindow>,
    pub policy_effective: String,
    pub policy_requested: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FramesResult {
    pub duration_seconds: f64,
    pub frames: Vec<FrameResult>,
    pub sampling: SamplingMeta,
}

/// Requested focus bounds; zero means "unset".
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct FocusBounds {
    pub start_seconds: f64,
    pub end_seconds: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioResult {
    pub channels: u32,
    pub data_uri: String,
    pub sample_rate_hz: u32,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioEnvelope {
    pub audio: AudioResult,
    pub duration_seconds: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubtitleStream {
    pub codec_name: String,
    pub stream_index: u64,
    pub webvtt: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubtitleResult {
    pub duration_seconds: f64,
    pub format_name: String,
    pub streams: Vec<SubtitleStream>,
}

/// The three extraction operations; tests substitute fakes, production uses
/// [`FfmpegExtractors`].
#[async_trait::async_trait]
pub(crate) trait Extractors: Send + Sync {
    async fn frames(
        &self,
        input: &[u8],
        frame_count: usize,
        policy: &str,
        focus: Option<FocusBounds>,
    ) -> Result<FramesResult, ExtractError>;
    async fn audio(&self, input: &[u8]) -> Result<AudioEnvelope, ExtractError>;
    async fn subtitles(&self, input: &[u8]) -> Result<SubtitleResult, ExtractError>;
}

pub(crate) struct FfmpegExtractors;

pub(crate) async fn run(executable: &str, args: &[&str]) -> Result<(String, String), ExtractError> {
    let mut child = Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ExtractError::RuntimeUnavailable(executable.to_owned())
            } else {
                failed(format!("{executable} failed: {error}"))
            }
        })?;
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let read = async {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let out_read = async {
            if let Some(pipe) = stdout.as_mut() {
                let _ = pipe.read_to_end(&mut out).await;
            }
        };
        let err_read = async {
            if let Some(pipe) = stderr.as_mut() {
                let _ = pipe.read_to_end(&mut err).await;
            }
        };
        tokio::join!(out_read, err_read);
        (out, err)
    };
    let ((out, err), status) = tokio::join!(read, child.wait());
    let status = status.map_err(|error| failed(format!("{executable} failed: {error}")))?;
    if !status.success() {
        return Err(failed(format!("{executable} failed: {status}")));
    }
    Ok((
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    ))
}

struct Probe {
    duration_seconds: f64,
    format_name: String,
}

/// Validates the container through ffprobe: a decodable video stream,
/// in-range dimensions, and a duration inside the cap.
async fn probe_local_video(input: &Path) -> Result<Probe, ExtractError> {
    let input = input.to_string_lossy();
    let (out, _) = run(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=index,codec_name,width,height:format=duration,format_name",
            "-of",
            "json",
            &input,
        ],
    )
    .await?;
    let probe: Value = serde_json::from_str(&out)
        .map_err(|error| failed(format!("ffprobe output unparseable: {error}")))?;
    let stream = probe
        .pointer("/streams/0")
        .ok_or_else(|| failed("video bridge input has no video stream"))?;
    let duration = probe
        .pointer("/format/duration")
        .and_then(Value::as_str)
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| *value > 0.0)
        .ok_or_else(|| failed("video bridge input has no measurable duration"))?;
    if duration > MAX_DURATION_SECONDS {
        return Err(ExtractError::DurationExceeded);
    }
    let width = stream.get("width").and_then(Value::as_u64).unwrap_or(0);
    let height = stream.get("height").and_then(Value::as_u64).unwrap_or(0);
    if width < 1
        || height < 1
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || width * height > MAX_PIXELS
    {
        return Err(failed("video bridge input dimensions are out of range"));
    }
    Ok(Probe {
        duration_seconds: duration,
        format_name: probe
            .pointer("/format/format_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

/// Copies the upload into a fresh temp directory (removed on drop).
fn write_input(
    prefix: &str,
    input: &[u8],
) -> Result<(tempfile::TempDir, std::path::PathBuf), ExtractError> {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(|error| failed(format!("video bridge temp dir: {error}")))?;
    let path = dir.path().join("input.video");
    std::fs::write(&path, input)
        .map_err(|error| failed(format!("video bridge input write: {error}")))?;
    Ok((dir, path))
}

/// Clamps the request bounds into the video; `None` when no bounds were sent.
pub(crate) fn resolve_focus_window(
    duration_seconds: f64,
    bounds: Option<FocusBounds>,
) -> Result<Option<FocusWindow>, ExtractError> {
    let Some(bounds) = bounds else {
        return Ok(None);
    };
    if bounds.start_seconds == 0.0 && bounds.end_seconds == 0.0 {
        return Ok(None);
    }
    let end = if bounds.end_seconds == 0.0 {
        duration_seconds
    } else {
        bounds.end_seconds
    };
    if end <= bounds.start_seconds {
        return Err(failed("video focus window must have a positive duration"));
    }
    Ok(Some(FocusWindow {
        start_seconds: bounds.start_seconds,
        end_seconds: end,
    }))
}

/// Spreads the requested count across the window, clamped to the whole
/// seconds it can fill.
pub(crate) fn calculate_frame_timestamps(duration_seconds: f64, requested: usize) -> Vec<f64> {
    let whole = duration_seconds as usize;
    let count = if whole >= 1 && requested > whole {
        whole
    } else {
        requested
    }
    .max(1);
    (0..count)
        .map(|index| (index as f64 + 0.5) * duration_seconds / count as f64)
        .collect()
}

pub(crate) fn parse_scene_change_timestamps(output: &str, duration_seconds: f64) -> Vec<f64> {
    let mut found: Vec<f64> = Vec::new();
    for capture in PTS_TIME.captures_iter(output) {
        let Ok(timestamp) = capture[1].parse::<f64>() else {
            continue;
        };
        if timestamp <= 0.0 || timestamp >= duration_seconds {
            continue;
        }
        let timestamp = format!("{timestamp:.3}")
            .parse::<f64>()
            .unwrap_or(timestamp);
        if !found.contains(&timestamp) {
            found.push(timestamp);
        }
    }
    found.sort_by(f64::total_cmp);
    found
}

/// Picks the frame timestamps for a policy. `uniform` spreads evenly;
/// `scene_aware`/`segment_aware` sample around detected scene changes and fall
/// back to uniform when the video shows none.
// shortcut: the reference's structural-analysis metrics (blur / freeze detection) are not
// ported; scene candidates drive both aware policies.
pub(crate) fn sampling_decision(
    duration_seconds: f64,
    requested: usize,
    policy: &str,
    scene_candidates: &[f64],
    focus: Option<FocusWindow>,
) -> (SamplingMeta, Vec<f64>) {
    let (start, end) = focus.map_or((0.0, duration_seconds), |window| {
        (window.start_seconds, window.end_seconds)
    });
    let uniform: Vec<f64> = calculate_frame_timestamps(end - start, requested)
        .into_iter()
        .map(|value| value + start)
        .collect();
    let in_window: Vec<f64> = scene_candidates
        .iter()
        .copied()
        .filter(|candidate| *candidate > start && *candidate < end)
        .collect();
    if policy == "uniform" || in_window.is_empty() {
        return (
            SamplingMeta {
                candidate_count: in_window.len(),
                focus_window: focus,
                policy_effective: "uniform".into(),
                policy_requested: policy.into(),
            },
            uniform,
        );
    }
    let timestamps = (0..uniform.len())
        .map(|index| {
            let pick = if uniform.len() == 1 {
                0
            } else {
                index * (in_window.len() - 1) / (uniform.len() - 1)
            };
            in_window[pick]
        })
        .collect();
    (
        SamplingMeta {
            candidate_count: in_window.len(),
            focus_window: focus,
            policy_effective: policy.into(),
            policy_requested: policy.into(),
        },
        timestamps,
    )
}

fn read_capped(path: &Path, min: usize, max: usize, what: &str) -> Result<Vec<u8>, ExtractError> {
    let bytes =
        std::fs::read(path).map_err(|error| failed(format!("{what} unreadable: {error}")))?;
    if bytes.len() < min || bytes.len() > max {
        return Err(failed(format!("{what} outside the byte budget")));
    }
    Ok(bytes)
}

#[async_trait::async_trait]
impl Extractors for FfmpegExtractors {
    async fn frames(
        &self,
        input: &[u8],
        frame_count: usize,
        policy: &str,
        focus: Option<FocusBounds>,
    ) -> Result<FramesResult, ExtractError> {
        let (dir, input_path) = write_input("9router-video-broker-", input)?;
        let input_arg = input_path.to_string_lossy().into_owned();
        let meta = probe_local_video(&input_path).await?;
        let window = resolve_focus_window(meta.duration_seconds, focus)?;
        let mut scene_candidates = Vec::new();
        if policy != "uniform" {
            let (out, err) = run(
                "ffmpeg",
                &[
                    "-nostdin",
                    "-hide_banner",
                    "-loglevel",
                    "info",
                    "-protocol_whitelist",
                    "file",
                    "-threads",
                    "1",
                    "-i",
                    &input_arg,
                    "-vf",
                    "select='gt(scene,0.3)',metadata=print",
                    "-an",
                    "-f",
                    "null",
                    "-",
                ],
            )
            .await?;
            // metadata=print logs to stderr by default.
            scene_candidates =
                parse_scene_change_timestamps(&format!("{out}\n{err}"), meta.duration_seconds);
        }
        let (sampling, timestamps) = sampling_decision(
            meta.duration_seconds,
            frame_count,
            policy,
            &scene_candidates,
            window,
        );
        let mut frames = Vec::with_capacity(timestamps.len());
        let mut total = 0usize;
        for (index, timestamp) in timestamps.iter().enumerate() {
            let frame_path = dir.path().join(format!("frame-{index:02}.jpg"));
            let frame_arg = frame_path.to_string_lossy().into_owned();
            let seek = format!("{timestamp:.3}");
            run(
                "ffmpeg",
                &[
                    "-nostdin",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-protocol_whitelist",
                    "file",
                    "-threads",
                    "1",
                    "-ss",
                    &seek,
                    "-i",
                    &input_arg,
                    "-frames:v",
                    "1",
                    "-q:v",
                    "2",
                    "-f",
                    "image2",
                    "-y",
                    &frame_arg,
                ],
            )
            .await?;
            let bytes = read_capped(
                &frame_path,
                1,
                FRAME_MAX_BYTES,
                &format!("video frame {index}"),
            )?;
            total += bytes.len();
            if total > FRAMES_TOTAL_MAX_BYTES {
                return Err(failed("video frames exceed the total byte budget"));
            }
            frames.push(FrameResult {
                data_uri: format!(
                    "data:image/jpeg;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ),
                timestamp_seconds: *timestamp,
            });
        }
        Ok(FramesResult {
            duration_seconds: meta.duration_seconds,
            frames,
            sampling,
        })
    }

    async fn audio(&self, input: &[u8]) -> Result<AudioEnvelope, ExtractError> {
        let (dir, input_path) = write_input("9router-video-audio-broker-", input)?;
        let input_arg = input_path.to_string_lossy().into_owned();
        let meta = probe_local_video(&input_path).await?;
        let output = dir.path().join("audio.wav");
        let output_arg = output.to_string_lossy().into_owned();
        let channels = AUDIO_CHANNELS.to_string();
        let rate = AUDIO_SAMPLE_RATE_HZ.to_string();
        let seconds = format!("{:.3}", meta.duration_seconds);
        run(
            "ffmpeg",
            &[
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file",
                "-threads",
                "1",
                "-i",
                &input_arg,
                "-vn",
                "-map",
                "0:a:0",
                "-ac",
                &channels,
                "-ar",
                &rate,
                "-sample_fmt",
                "s16",
                "-t",
                &seconds,
                "-f",
                "wav",
                "-y",
                &output_arg,
            ],
        )
        .await?;
        let bytes = read_capped(&output, 1, AUDIO_MAX_BYTES, "video audio")?;
        Ok(AudioEnvelope {
            audio: AudioResult {
                channels: AUDIO_CHANNELS,
                data_uri: format!(
                    "data:audio/wav;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                ),
                sample_rate_hz: AUDIO_SAMPLE_RATE_HZ,
            },
            duration_seconds: meta.duration_seconds,
        })
    }

    async fn subtitles(&self, input: &[u8]) -> Result<SubtitleResult, ExtractError> {
        let (dir, input_path) = write_input("9router-video-subtitle-", input)?;
        let input_arg = input_path.to_string_lossy().into_owned();
        let meta = probe_local_video(&input_path).await?;
        let (out, _) = run(
            "ffprobe",
            &[
                "-v",
                "error",
                "-select_streams",
                "s",
                "-show_entries",
                "stream=index,codec_type,codec_name",
                "-of",
                "json",
                &input_arg,
            ],
        )
        .await?;
        let probe: Value = serde_json::from_str(&out)
            .map_err(|error| failed(format!("ffprobe output unparseable: {error}")))?;
        let mut result = SubtitleResult {
            duration_seconds: meta.duration_seconds,
            format_name: meta.format_name,
            streams: Vec::new(),
        };
        let deadline = tokio::time::Instant::now() + SUBTITLE_DEADLINE;
        for stream in probe
            .get("streams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let codec = stream
                .get("codec_name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if stream.get("codec_type").and_then(Value::as_str) != Some("subtitle")
                || !SUBTITLE_CODECS.contains(&codec)
            {
                continue;
            }
            if result.streams.len() >= SUBTITLE_MAX_STREAMS {
                break;
            }
            let index = stream.get("index").and_then(Value::as_u64).unwrap_or(0);
            let output = dir.path().join(format!("subtitle-{index}.vtt"));
            let output_arg = output.to_string_lossy().into_owned();
            let map = format!("0:s:{}", result.streams.len());
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            tokio::time::timeout(
                remaining,
                run(
                    "ffmpeg",
                    &[
                        "-nostdin",
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-protocol_whitelist",
                        "file",
                        "-threads",
                        "1",
                        "-i",
                        &input_arg,
                        "-map",
                        &map,
                        "-f",
                        "webvtt",
                        "-y",
                        &output_arg,
                    ],
                ),
            )
            .await
            .map_err(|_| failed("video subtitle extraction timed out"))??;
            let webvtt = read_capped(
                &output,
                0,
                SUBTITLE_MAX_BYTES,
                &format!("video subtitle stream {index}"),
            )?;
            result.streams.push(SubtitleStream {
                codec_name: codec.to_owned(),
                stream_index: index,
                webvtt: String::from_utf8_lossy(&webvtt).into_owned(),
            });
        }
        Ok(result)
    }
}
