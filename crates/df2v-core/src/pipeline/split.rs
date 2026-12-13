//! Splitting a set into videos: how many packets fit in one video (SPEC §9.4).
//!
//! Pure arithmetic, no I/O. [`Timeline`] describes how one video is laid out
//! (lead-in, data pictures with a periodic manifest, lead-out) and is used by
//! the writer too, so the budget and the written videos always agree.

use serde::{Deserialize, Serialize};

use crate::params::LayoutParams;
use crate::{Error, Result};

/// How the packets are divided between videos (SPEC §9.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SplitPolicy {
    /// The smallest number of videos that keeps each within every limit given.
    /// The size limit is judged from an estimated bitrate
    /// ([`estimated_bytes_per_sec`]), so it is approximate.
    Limits {
        max_duration_secs: Option<f64>,
        max_size_bytes: Option<u64>,
    },
    /// Exactly this many videos.
    Videos { count: u16 },
}

impl Default for SplitPolicy {
    /// 60 minutes per video, no size limit.
    fn default() -> Self {
        SplitPolicy::Limits {
            max_duration_secs: Some(3600.0),
            max_size_bytes: None,
        }
    }
}

impl SplitPolicy {
    /// The shortest video duration the limits allow, in seconds; `None` for a
    /// fixed video count. `Limits` with no limit at all means 60 minutes.
    pub fn limit_secs(&self, layout: &LayoutParams) -> Option<f64> {
        let SplitPolicy::Limits {
            max_duration_secs,
            max_size_bytes,
        } = self
        else {
            return None;
        };
        let by_size = max_size_bytes.map(|b| b as f64 / estimated_bytes_per_sec(layout));
        Some(match (max_duration_secs, by_size) {
            (Some(d), Some(s)) => d.min(s),
            (Some(d), None) => *d,
            (None, Some(s)) => s,
            (None, None) => 3600.0,
        })
    }
}

/// Rough H.264 (CRF 16) cost of one distinct picture, in bits per pixel.
/// Measured about 0.24 on 1080p grid frames of random data (R = 2); rounded
/// up so a size limit errs on the side of smaller videos. Repeated pictures
/// are nearly free. An estimate only: the encode report gives the real sizes.
pub const ESTIMATED_BITS_PER_PIXEL: f64 = 0.35;

/// Estimated file bytes per second of video for `layout`.
pub fn estimated_bytes_per_sec(layout: &LayoutParams) -> f64 {
    let pictures_per_sec = f64::from(layout.fps) / f64::from(layout.repeat.max(1));
    f64::from(layout.width) * f64::from(layout.height) * pictures_per_sec * ESTIMATED_BITS_PER_PIXEL
        / 8.0
}

/// Picture counts that shape one video, all in distinct pictures (each shown
/// `repeat` times).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeline {
    pub repeat: u32,
    /// Tiles (packets) per data picture.
    pub slots: usize,
    /// Manifest pictures before the data.
    pub lead_in: u64,
    /// Manifest pictures after the data.
    pub lead_out: u64,
    /// Data pictures between manifest repeats.
    pub interval: u64,
    /// Pictures in one full manifest cycle.
    pub cycle: u64,
}

impl Timeline {
    /// Build from the layout and timing options; `cycle` is the number of
    /// pictures in one full manifest. Lead-in and lead-out are at least one
    /// cycle so the whole manifest is always present.
    pub fn new(
        layout: &LayoutParams,
        slots: usize,
        lead_in_secs: f64,
        lead_out_secs: f64,
        interval_secs: f64,
        cycle: u64,
    ) -> Self {
        let pictures_for =
            |secs: f64| (secs * f64::from(layout.fps) / f64::from(layout.repeat)).ceil() as u64;
        Timeline {
            repeat: layout.repeat,
            slots,
            lead_in: pictures_for(lead_in_secs).max(cycle),
            lead_out: pictures_for(lead_out_secs).max(cycle),
            interval: pictures_for(interval_secs).max(1),
            cycle,
        }
    }

    /// Pictures in a video carrying `packets` packets.
    pub fn pictures_for_packets(&self, packets: u64) -> u64 {
        let data = packets.div_ceil(self.slots as u64);
        let repeats = if data == 0 {
            0
        } else {
            (data - 1) / self.interval * self.cycle
        };
        self.lead_in + data + repeats + self.lead_out
    }

    /// Most packets a video can carry within `max_pictures` pictures.
    /// Zero when even the lead-in and lead-out do not fit.
    pub fn packet_budget(&self, max_pictures: u64) -> u64 {
        // pictures_for_packets grows with the data pictures; search them.
        let (mut lo, mut hi) = (0u64, max_pictures);
        if self.pictures_for_packets(0) > max_pictures {
            return 0;
        }
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if self.pictures_for_packets(mid * self.slots as u64) <= max_pictures {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo * self.slots as u64
    }

    /// Packet budget of a video limited to `secs` seconds.
    pub fn packet_budget_for_secs(&self, secs: f64, fps: u32) -> u64 {
        let frames = (secs * f64::from(fps)).floor().max(0.0) as u64;
        self.packet_budget(frames / u64::from(self.repeat))
    }
}

/// Videos needed for `total` packets when a video holds `budget` at most
/// (at least 1). `budget == 0` is an error.
pub fn videos_needed(total: u64, budget: u64) -> Result<u64> {
    if budget == 0 {
        return Err(Error::InvalidInput(
            "the video length limit is too short to hold any data".into(),
        ));
    }
    Ok(total.div_ceil(budget).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tl() -> Timeline {
        // 2 tiles per picture, lead-in 3, lead-out 2, manifest every 4 data
        // pictures, 1 picture per manifest cycle.
        Timeline {
            repeat: 2,
            slots: 2,
            lead_in: 3,
            lead_out: 2,
            interval: 4,
            cycle: 1,
        }
    }

    #[test]
    fn pictures_for_packets_counts_every_part() {
        let t = tl();
        assert_eq!(t.pictures_for_packets(0), 5);
        assert_eq!(t.pictures_for_packets(1), 3 + 1 + 2);
        assert_eq!(t.pictures_for_packets(8), 3 + 4 + 2); // 4 pictures
        assert_eq!(t.pictures_for_packets(9), 3 + 5 + 1 + 2); // one repeat
        assert_eq!(t.pictures_for_packets(20), 3 + 10 + 2 + 2);
    }

    #[test]
    fn budget_is_the_largest_that_fits() {
        let t = tl();
        // 15 pictures: 5 fixed, 10 for data and repeats. 8 data pictures need
        // 1 repeat (9) -> fits; 9 data need 2 repeats (11) -> too many.
        assert_eq!(t.packet_budget(15), 16);
        assert_eq!(t.packet_budget(14), 16); // 8 data pictures + 1 repeat = 9 free
        for max in 0..60 {
            let b = t.packet_budget(max);
            if max >= 5 {
                assert!(t.pictures_for_packets(b) <= max, "max {max}");
                assert!(t.pictures_for_packets(b + 2) > max, "max {max}");
            } else {
                assert_eq!(b, 0);
            }
        }
    }

    #[test]
    fn budget_from_seconds_floors_to_whole_pictures() {
        let t = tl();
        // 10 fps, repeat 2: 3.9 s = 39 frames = 19 pictures.
        assert_eq!(t.packet_budget_for_secs(3.9, 10), t.packet_budget(19));
        assert_eq!(t.packet_budget_for_secs(0.1, 10), 0);
    }

    #[test]
    fn exact_one_hour_default_budget() {
        // 1080p grid at 30 fps, repeat 2: one packet per picture; 2 s lead-in
        // (30 pictures), 1 s lead-out (15), manifest every 10 s (150 pictures)
        // taking 3 pictures per cycle.
        let layout = LayoutParams::default();
        let t = Timeline::new(&layout, 1, 2.0, 1.0, 10.0, 3);
        assert_eq!((t.lead_in, t.lead_out, t.interval), (30, 15, 150));
        // 3600 s = 108000 frames = 54000 pictures; 45 fixed; 53955 left for
        // data + 3 per 150: data D with D + 3*floor((D-1)/150) <= 53955.
        let b = t.packet_budget_for_secs(3600.0, 30);
        assert_eq!(b, 52_899);
        assert!(t.pictures_for_packets(b) <= 54_000);
        assert!(t.pictures_for_packets(b + 1) > 54_000);
    }

    #[test]
    fn videos_needed_rounds_up() {
        assert_eq!(videos_needed(10, 5).unwrap(), 2);
        assert_eq!(videos_needed(11, 5).unwrap(), 3);
        assert_eq!(videos_needed(0, 5).unwrap(), 1);
        assert!(videos_needed(1, 0).is_err());
    }

    #[test]
    fn limit_secs_takes_the_stricter_limit() {
        let l = LayoutParams::default();
        let per_sec = estimated_bytes_per_sec(&l);
        let p = |d, b| SplitPolicy::Limits {
            max_duration_secs: d,
            max_size_bytes: b,
        };
        assert_eq!(p(Some(90.0), None).limit_secs(&l), Some(90.0));
        assert_eq!(p(None, None).limit_secs(&l), Some(3600.0));
        let by_size = p(None, Some((per_sec * 10.0) as u64))
            .limit_secs(&l)
            .unwrap();
        assert!((by_size - 10.0).abs() < 1e-3);
        assert_eq!(p(Some(5.0), Some(u64::MAX)).limit_secs(&l), Some(5.0));
        assert!(
            (p(Some(500.0), Some((per_sec * 10.0) as u64))
                .limit_secs(&l)
                .unwrap()
                - 10.0)
                .abs()
                < 1e-3
        );
        assert_eq!(SplitPolicy::Videos { count: 3 }.limit_secs(&l), None);
    }

    #[test]
    fn size_estimate_scales_with_pictures() {
        let l = LayoutParams::default();
        let a = estimated_bytes_per_sec(&l);
        let b = estimated_bytes_per_sec(&LayoutParams { repeat: 4, ..l });
        assert!((a / b - 2.0).abs() < 1e-9);
    }
}
