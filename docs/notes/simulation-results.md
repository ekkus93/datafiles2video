# Simulation results (M7)

First runs of `df2v_core::simulate` on this machine (release build, ffmpeg 4.4,
20 cores). **The profile bitrates are starting assumptions** (SPEC §11.2) and
have not been calibrated against real uploads (M9). Treat everything below as
relative, not absolute.

## Setup

- Input: random bytes, 3 MB (scenario table) and 1 MB (sweeps). Frame 1920x1080,
  30 fps, `repeat = 2` (the default), 15% repair, default lead-in/out.
- Profiles (exact ffmpeg args in `simulate.rs`, `Step::ffmpeg_args`):
  - `yt-1080p-avc`: libx264 veryfast, `-b:v 4000k -maxrate 6000k -bufsize 8000k -g 60`
  - `yt-1080p-vp9`: libvpx-vp9 `-deadline realtime -cpu-used 8 -row-mt 1 -b:v 2500k -g 120`
  - `yt-720p`: scale to 1280x720 (decoder sees 720p), same VP9 args at 1500k
  - `harsh`: fps 30 to 25, scale to 960x540 and back to 1920x1080, VP9 at 800k
- "margin" = recovery margin. For successes it is the whole-set estimate
  (`(unique - needed) / needed`, about 0.15 = the repair ratio, so it only says
  "no loss"); for failures it is exact (min over blocks) and negative.

## Caveat: the VP9 profiles are gentler than their nominal bitrate

libvpx-vp9 cannot reach its target bitrate on this content. On a 1080p test
clip of random 4 px blocks, `-b:v 2500k` produced about 10 Mbit/s even with
two-pass `-deadline good`, and about 23 Mbit/s with `realtime`; lowering the
target to 200k still gave about 15 Mbit/s on pure noise. The transcoded files in
the table below confirm it (VP9 outputs are larger than the H.264 ones). So
`yt-1080p-vp9` mostly measures VP9's quantisation artefacts at a bitrate several
times the nominal one. x264 with `-maxrate/-bufsize` does honour its bitrate, so
`yt-1080p-avc` is the strict profile today. Real YouTube VP9 will probably be
harsher than our `yt-1080p-vp9`; M9 calibration should settle this (possible
fixes: `-qmin` floors, or a CRF-capped step).

## Scenarios, all profiles (3 MB)

Throughput is file bytes per second of video. "ok" = SHA-256 matches.

| Codec | Throughput | clean | avc 4M | vp9 2.5M | 720p | harsh |
|---|---|---|---|---|---|---|
| QR default (v40, M, 5 px) | 56 kB/s | ok | **fail** (loss 88%) | ok | ok | ok |
| Grid 4 px, 2 levels, RS32 | 149 kB/s | ok | **fail** (loss 69%) | ok | ok (loss 0.8%) | ok |
| Grid 4 px, 4 levels, RS32 | 260 kB/s | ok | **fail** (98%) | **fail** (93%) | **fail** (92%) | **fail** (95%) |

Other numbers: QR clean file is 275 MB (1604 frames), grid-2 24 MB (604
frames). Decoding a failing QR video is very slow (428 s for the AVC case,
versus 6 s for a passing one); failing grid decodes take 5 to 30 s.

## Grid sweep (1 MB, repeat 2)

block_px {3,4,5,6} x levels {2,4} x RS parity {32,64}, on `yt-1080p-vp9` and
`yt-720p` (all 16 settings x 2 profiles). Result (ok on both profiles):

| block_px | levels | RS parity | Throughput | Both ok |
|---|---|---|---|---|
| 3 | 2 | 32 | 160 kB/s | no (loss 51% / 47%) |
| 3 | 2 | 64 | 147 kB/s | vp9 only |
| 3 | 4 | 32/64 | 205 to 214 kB/s | no |
| 4 | 2 | 32 | 115 kB/s | yes |
| 4 | 2 | 64 | 103 kB/s | yes |
| 4 | 4 | 32/64 | 158 to 170 kB/s | no (loss 74 to 80%) |
| 5 | 2 | 32 / 64 | 82 / 73 kB/s | yes |
| 5 | 4 | 32/64 | 120 to 133 kB/s | no |
| 6 | 2 | 32 / 64 | 61 / 54 kB/s | yes |
| 6 | 4 | 32/64 | 94 to 105 kB/s | no |

Ranking (margin threshold 0): b4/L2/RS32, b4/L2/RS64, b5/L2/RS32, b5/L2/RS64,
b6/L2/RS32, b6/L2/RS64. Levels 4 failed everywhere, even at 6 px.

Because the AVC profile is the strict one, I also ran block_px {5,6,8} x
levels 2 x RS {32,64} on `yt-1080p-avc` only: 5 and 6 px fail (loss 59 to 76%),
**8 px passes** (35.6 kB/s with RS32, 31 kB/s with RS64). I did not run the
levels-4 or 3-4 px combinations on AVC, since they already fail on VP9.

The 3 MB table uses throughput over the whole video including lead-in/out;
the 1 MB sweep numbers are lower for the same settings (115 vs 149 kB/s at
4 px) because the fixed lead-in/out is a larger share of a short video.

## Recommendations

Under these (assumed) profiles:

- **Grid defaults: keep `block_px = 4`, `levels = 2`, `rs_parity = 32`**
  (SPEC §8.3 starting values) if VP9-only is the target; they pass VP9, 720p,
  harsh and clean, with 2.7x the QR throughput. Do not ship 4 levels.
  RS64 costs about 10% throughput and did not improve any outcome, so RS32 stays.
- **If AVC at 4 Mbit/s is a realistic target, use `block_px = 8`** (about
  35 kB/s, still roughly 60% of QR's throughput); 4 to 6 px fail there. Whether
  the real target is VP9-grade (4 px) or AVC-grade (8 px) depends on the bitrate
  assumptions and on real uploads, so M9 must settle it. Until then: default
  4 px, and tell users to retry with `--block-px 8` if a real upload fails.
- **QR defaults: v40, ECC M, 5 px survive VP9, 720p and harsh but fail AVC 4M.**
  The QR path is far slower to encode, detect and fail (see above); a lower
  version or larger module would be needed for AVC. I did not sweep QR.
- **The grid should become the default codec.** It is 2.7x faster per second of
  video, produces about 10x smaller clean files, decodes 5 to 10x faster, and
  survived everything QR survived. Keep QR as the baseline/fallback and for the
  manifest, as planned.
- Profile `harsh` passed for both 2-level codecs; it is not harsh enough to
  discriminate (the VP9 bitrate overshoot above is the likely reason).

## Method notes and what was trimmed

- Scenario runs used 3 MB; sweeps used 1 MB to keep each run in seconds.
- The sweep was not run on all five profiles, only the ones named above
  (`yt-1080p-vp9`, `yt-720p`; a short AVC follow-up).
- `yt-1080p-av1` exists but was not run (libaom is slow).
- Only one random file per setting; no repeated trials. Margins at success are
  an estimate (see above), so they cannot rank successful settings.
