use std::{collections::VecDeque, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use rdp_use_protocol::{
    DesktopObserveRequest, DesktopObserveResponse, Rect,
    frame::{FrameError, compute_dirty_bbox, crop_rgba, encode_png, rgba_len},
    ipc::MAX_FRAME_BYTES,
};
use uuid::Uuid;

use crate::{
    Caller,
    worker::{WorkerError, WorkerFrame},
};

const MAX_BASELINES: usize = 8;
const MAX_BASELINE_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn valid_geometry(width: u32, height: u32) -> bool {
    rgba_len(width, height).is_ok_and(|length| length <= MAX_FRAME_BYTES)
}

#[derive(PartialEq, Eq)]
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    pixels: Vec<u8>,
}

impl Frame {
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

impl TryFrom<WorkerFrame> for Frame {
    type Error = WorkerError;

    fn try_from(frame: WorkerFrame) -> Result<Self, Self::Error> {
        let WorkerFrame {
            width,
            height,
            rgba_base64,
        } = frame;
        if !valid_geometry(width, height) {
            return Err(WorkerError::Protocol);
        }
        let pixels = STANDARD
            .decode(rgba_base64)
            .map_err(|_| WorkerError::Protocol)?;
        if rgba_len(width, height).ok() != Some(pixels.len()) {
            return Err(WorkerError::Protocol);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObservationMode {
    Api,
    Stream,
}

struct Baseline {
    id: String,
    caller: Caller,
    region: Rect,
    pixels: Arc<Vec<u8>>,
}

/// All retained baselines belong to one generation and one full-desktop geometry.
#[derive(Default)]
pub(crate) struct Observations {
    baselines: VecDeque<Baseline>,
}

impl Observations {
    pub fn clear(&mut self) {
        self.baselines.clear();
    }

    pub fn owns(&self, caller: Caller, id: &str) -> bool {
        self.baselines
            .iter()
            .any(|baseline| baseline.caller == caller && baseline.id == id)
    }

    pub fn capture(
        &mut self,
        caller: Caller,
        generation: u64,
        human_takeover: bool,
        request: DesktopObserveRequest,
        frame: Frame,
        mode: ObservationMode,
    ) -> Result<DesktopObserveResponse, FrameError> {
        let Frame {
            width,
            height,
            pixels,
        } = frame;
        let desktop = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let region = request.region.unwrap_or(desktop);
        let cropped = (region != desktop)
            .then(|| crop_rgba(&pixels, width, height, region))
            .transpose()?;
        let observed_pixels = cropped.as_deref().unwrap_or(&pixels);
        let baseline = request.since.as_deref().and_then(|id| {
            self.baselines
                .iter()
                .find(|entry| entry.id == id && entry.caller == caller && entry.region == region)
        });
        let dirty = baseline
            .map(|before| {
                compute_dirty_bbox(&before.pixels, observed_pixels, region.width, region.height)
            })
            .transpose()?
            .flatten();
        let unchanged = baseline.is_some() && dirty.is_none();
        let baseline_reset = request.since.is_some() && baseline.is_none();
        let (crop, png_base64) = if unchanged {
            (None, None)
        } else if baseline_reset || mode == ObservationMode::Stream {
            (
                None,
                Some(STANDARD.encode(encode_png(&pixels, width, height)?)),
            )
        } else if let Some(dirty) = dirty {
            let delta = crop_rgba(observed_pixels, region.width, region.height, dirty)?;
            let crop = Rect {
                x: dirty.x + region.x,
                y: dirty.y + region.y,
                ..dirty
            };
            (
                Some(crop),
                Some(STANDARD.encode(encode_png(&delta, dirty.width, dirty.height)?)),
            )
        } else {
            let png = encode_png(observed_pixels, region.width, region.height)?;
            (request.region, Some(STANDARD.encode(png)))
        };

        let observation_id = if let Some(previous) =
            baseline.filter(|_| unchanged && mode == ObservationMode::Stream)
        {
            previous.id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            let pixels = match baseline.filter(|_| unchanged) {
                Some(previous) => Arc::clone(&previous.pixels),
                None => Arc::new(cropped.unwrap_or(pixels)),
            };
            self.baselines.push_back(Baseline {
                id: id.clone(),
                caller,
                region,
                pixels,
            });
            self.prune();
            id
        };
        Ok(DesktopObserveResponse {
            observation_id,
            generation,
            width,
            height,
            unchanged,
            baseline_reset,
            human_takeover,
            crop,
            png_base64,
        })
    }

    fn prune(&mut self) {
        let mut bytes = self
            .baselines
            .iter()
            .map(|baseline| baseline.pixels.len())
            .sum::<usize>();
        while self.baselines.len() > MAX_BASELINES || bytes > MAX_BASELINE_BYTES {
            let Some(oldest) = self.baselines.pop_front() else {
                break;
            };
            bytes -= oldest.pixels.len();
        }
    }
}
