# df2v Specification

**Project:** datafiles2video
**Command:** `df2v`
**Status:** Draft v0.1 (2026-12-12)
**License:** Apache-2.0

---

## 1. Overview

`df2v` encodes any data file into one or more video files made of
machine-readable frames (QR codes at first, a denser block grid later). The
videos are designed to survive upload to YouTube and its lossy re-encoding.
After downloading the videos again, `df2v` decodes them back into the original
file, byte for byte, and verifies the result.

### 1.1 Goals

1. **Round-trip integrity:** the decoded file is identical to the input, and a
   SHA-256 check confirms it.
2. **Survive YouTube:** tolerate lossy recompression (VP9, AV1, H.264), color
   subsampling (4:2:0), blur, frame-rate changes, and dropped or duplicated
   frames.
3. **Layered error handling:** detect corruption at every level and repair it
   where possible.
4. **Known expectations:** the decoder always knows which frames and videos it
   expects and can report exactly what's missing.
5. **Multi-video splitting:** one file can be spread across several videos.
   They can be decoded in any order and over several sessions.
6. **Swappable frame formats:** the way bytes become pixels sits behind a trait,
   so QR and block-grid formats can be compared and replaced.
7. **Frontend-agnostic core:** all logic lives in a library, so a TUI, Tauri
   desktop app, or MCP server can be added later without restructuring.

### 1.2 Non-goals (v1)

- Encryption. Users can encrypt before encoding. Built-in encryption is a
  possible future feature (§14).
- Phone scanning or human-readable output.
- Uploading to or downloading from YouTube. Users do that themselves, for
  example with `yt-dlp`.
- Real-time streaming.

### 1.3 Risks and caveats

- **Terms of service:** using YouTube as file storage may break its terms.
  Videos or accounts could be removed. `df2v` must not be the only copy of
  important data. The README must say so.
- **Platform changes:** YouTube's encoding pipeline changes over time. Defaults
  must be checked with real uploads (§11.3) and re-tuned when needed.
- **Throughput:** expect roughly tens to a few hundred KB of payload per second
  of video. Large files mean long videos.

---

## 2. Terminology

| Term | Meaning |
|---|---|
| **Payload** | The input file's bytes. |
| **Symbol** | A fixed-size piece of data made by the error-correction (FEC) layer. Either a *source* symbol (original data) or a *repair* symbol (recovery data). |
| **Packet** | One symbol plus its RaptorQ ID (block number and symbol index). |
| **Frame record** | One self-contained, checksummed unit: header + body + CRC32. It carries one packet or one part of the manifest. Has a global sequence number. |
| **Tile** | One machine-readable image area holding exactly one frame record, e.g. one QR code. |
| **Video frame** | One picture in the video. Holds one or more tiles. |
| **Repeat count (R)** | How many consecutive video frames show the same picture. |
| **Manifest** | Metadata that describes the whole encoding: file info, settings, FEC parameters, and which frames are in which video. |
| **Codec** | A frame format that turns a frame record's bytes into a tile image and back (`QrCodec`, `GridCodec`). Not to be confused with the video codec. |
| **Set** | All the videos produced by one `encode` run. Identified by its `set_id`. |

---

## 3. Architecture

### 3.1 Workspace layout

```
datafiles2video/
├── Cargo.toml              # workspace
├── crates/
│   ├── df2v-core/          # library: all logic, no terminal output
│   └── df2v-cli/           # binary `df2v`: arguments, progress display, output
├── docs/
│   ├── SPEC.md
│   └── TODO.md
└── tests/fixtures/         # small sample input files
```

Future crates (not in v1): `df2v-tui` (ratatui), `df2v-tauri`, `df2v-mcp`
(the `rmcp` crate).

### 3.2 Layers in `df2v-core`

```
           pipeline  (encode, Decoder, inspect, simulate)
              │
  ┌───────────┼─────────────┬──────────────┐
  │           │             │              │
manifest    fec          layout          video
  │       (RaptorQ)   (tiles → frame)  (ffmpeg I/O)
  │           │             │
  └──── container ─────── codec
       (frame record)   (QrCodec, GridCodec)
```

| Module | Job |
|---|---|
| `container` | Frame record format: build, parse, CRC check (§5). |
| `manifest` | Manifest struct, serialization, splitting into parts and putting them back together (§6). |
| `fec` | Wraps RaptorQ: plans source blocks, makes source and repair packets, rebuilds blocks (§7). |
| `codec` | The `FrameCodec` trait and its versions (§8). |
| `layout` | Places tiles into a video frame, and finds tiles in a decoded frame (§9). |
| `video` | `VideoWriter` and `VideoReader` traits; the ffmpeg-based versions (§10). |
| `pipeline` | Top-level operations used by every frontend (§12). |
| `progress` | Progress events and the cancel token (§12.3). |
| `error` | Error types (§12.4). |

### 3.3 Design rules

1. The library never prints, reads from stdin, or exits the process.
2. Long operations report progress through events and accept a cancel token.
3. Options, reports, and status are plain structs that implement serde
   `Serialize` / `Deserialize`.
4. The library API is synchronous. It may use threads (rayon) internally.
   Async frontends call it through `spawn_blocking` or similar.
5. No global state. Everything a call needs is passed in.
6. External programs (ffmpeg, ffprobe) are found and run only inside the
   `video` module.

---

## 4. Data flow

### 4.1 Encode

1. Read the input file. Compute its SHA-256 and size.
2. Choose the codec settings. They give the tile capacity in bytes; subtract
   the frame record overhead to get the RaptorQ symbol size (§7.2).
3. Plan the FEC source blocks and make source and repair packets.
4. Put packets in transmission order (§7.4) and give each a global sequence
   number.
5. Split the sequence into videos (§9.4) and build the manifest.
6. For each video: write lead-in manifest frames, then packet frames with a
   manifest repeat at a fixed interval, then a lead-out.
7. Render each frame record as a tile, lay tiles into video frames, repeat each
   video frame R times, and send the frames to ffmpeg.
8. Return an `EncodeReport`.

### 4.2 Decode

1. For each video, read frames from ffmpeg as grayscale pictures at their
   native resolution.
2. Find and decode every tile in each frame. Parse the frame records and
   discard any that fail the CRC check. Discard repeats by sequence number.
3. Rebuild the manifest from its parts once enough are found.
4. Pass packets to the RaptorQ decoder, one decoder per source block.
5. After every video, update the status: which blocks are complete, how many
   symbols each block still needs, which videos haven't been seen.
6. When every block is rebuilt, write the output, check its size and SHA-256,
   and move it into place.

---

## 5. Frame record format (container v1)

All integers are little-endian.

| Offset | Size | Field | Notes |
|---|---|---|---|
| 0 | 4 | `magic` | ASCII `DF2V` |
| 4 | 1 | `version` | `1` |
| 5 | 1 | `kind` | `0` = manifest part, `1` = packet |
| 6 | 1 | `flags` | `0` in v1. Decoders ignore bits they don't know. |
| 7 | 1 | `reserved` | `0` |
| 8 | 8 | `set_id` | See §5.1 |
| 16 | 4 | `seq` | Packet: global sequence number. Manifest part: part index. |
| 20 | 2 | `video_index` | 0-based number of the video this frame record is in |
| 22 | 2 | `video_count` | Number of videos in the set |
| 24 | 2 | `body_len` | Length of the body in bytes |
| 26 | n | `body` | Packet bytes (§7.3) or manifest part (§6.3) |
| 26+n | 4 | `crc32` | CRC-32 (IEEE) of bytes `0 .. 26+n` |

Fixed overhead: **30 bytes**.

### 5.1 `set_id`

`set_id` = the first 8 bytes of
`SHA-256(file_sha256 ‖ canonical serialization of the encoding settings)`.

It's deterministic. Encoding the same file with different settings gives a
different `set_id`, so the decoder can never mix packets from incompatible
encodings.

### 5.2 Validation rules

A frame record is accepted only if:
- the magic matches and the version is supported,
- `body_len` matches the decoded tile length,
- the CRC32 matches,
- once a manifest is known, `set_id` and `video_count` match it.

A rejected frame record is counted in the statistics and otherwise ignored.

---

## 6. Manifest

### 6.1 Contents

```rust
struct Manifest {
    format_version: u16,          // 1
    tool_version: String,         // df2v version that encoded it
    set_id: [u8; 8],
    created_unix: u64,
    file: FileInfo,
    codec: CodecParams,           // enum: Qr { .. } | Grid { .. }
    layout: LayoutParams,         // resolution, tiles per frame, repeat count, fps
    fec: FecParams,
    videos: Vec<VideoPlan>,
}

struct FileInfo {
    name: Option<String>,         // file name only; None with --no-name (§6.5)
    size: u64,
    sha256: [u8; 32],
    modified_unix: Option<i64>,   // last-modified time, seconds since epoch
    unix_mode: Option<u32>,       // permission bits & 0o777; None off Unix
}

struct FecParams {
    oti: [u8; 12],                // RaptorQ ObjectTransmissionInformation
    symbol_size: u16,
    source_blocks: u16,
    source_symbols: u32,          // total over all blocks
    repair_symbols: u32,          // total over all blocks
    repair_ratio_permille: u16,   // e.g. 150 = 15%
}

struct VideoPlan {
    index: u16,
    first_seq: u32,               // inclusive
    last_seq: u32,                // inclusive
}
```

### 6.2 Serialization

The manifest is serialized with `postcard` (compact binary, serde-based). Its
first field is `format_version`, so later versions can be detected before the
rest is read.

### 6.3 Splitting into frame records

The serialized manifest can be bigger than one tile. It is split into parts.
Each part's body is:

| Size | Field |
|---|---|
| 2 | `part_count` |
| 4 | `manifest_len` (total serialized bytes) |
| m | part bytes |

The header's `seq` field holds the part index. The decoder puts the manifest
back together once it has every part index from `0 .. part_count`.

### 6.4 Repetition

- **Lead-in:** each video starts with the complete manifest, repeated to fill
  `lead_in` seconds (default 2 s). This also helps with weaker video quality
  at the start of a stream.
- **Periodic repeat:** the complete manifest is inserted again every
  `manifest_interval` seconds (default 10 s).
- **Lead-out:** the manifest again, for `lead_out` seconds (default 1 s).

Every video carries the full manifest, so any one video tells the decoder about
the whole set.

**Manifest frames are always QR codes,** whatever codec the data frames use,
with fixed settings: version 20, ECC Q (382 bytes per code), 6 px modules,
4-module quiet zone, as many codes per frame as fit (3 at 1080p). QR codes
locate themselves, so the decoder can read the manifest without knowing any
settings, then learn the data codec, resolution and grid layout from it.

### 6.5 File metadata and privacy

- The encoder records the file's last-modified time and, on Unix, its
  permission bits (masked to `0o777`; setuid, setgid and sticky bits are never
  stored). `decode` restores both by default; `--no-restore-metadata` skips it.
  Permissions are restored only on Unix. The modified time is set first,
  through a writable handle, and the permission mode last, so a read-only
  original (e.g. `0o444`) keeps its timestamp (`docs/REVIEW_FIXES_SPEC.md` §3).
- The manifest is not encrypted: anyone who decodes a video can read it.
  `encode --no-name` hides the original name:
  - `FileInfo.name` is `None`, and `modified_unix` / `unix_mode` are not stored.
  - Video file names use `df2v-<set_id as 16 hex digits>` instead of the
    file's stem (§9.4), so the name doesn't leak through the uploads either.
  - On decode without `-o`, the output is named `df2v-<set_id hex>.bin`.
- The file size and SHA-256 are always stored; they're needed for
  verification.

---

## 7. Error correction across frames (FEC)

### 7.1 Scheme

RaptorQ (RFC 6330), using the `raptorq` crate. It's a fountain code: a source
block of K symbols can usually be rebuilt from any K, or slightly more, of its
source and repair symbols, regardless of which ones are lost.

### 7.2 Symbol size

```
symbol_size = tile_capacity − 30 (frame record overhead) − 4 (packet ID)
```

rounded down to a multiple of the alignment RaptorQ requires (`Al`; 8 bytes by
default).

### 7.3 Packet body

The `raptorq` crate's `EncodingPacket` serialization: the 4-byte payload ID
(source block number `u8`, encoding symbol ID `u24`) followed by
`symbol_size` bytes of symbol data.

### 7.4 Transmission order

- Packets are interleaved **round-robin across source blocks**, so a burst of
  lost frames is spread across blocks instead of wiping out one.
- Each block's repair symbols are spread **evenly** through the stream, not
  placed at the end. Every video then carries its fair share of repair data.

### 7.5 Repair ratio

- Default: **15%** extra (`--repair 15`).
- Option `--survive-lost-videos k` (default 0 = off): raise the repair ratio enough that the file
  can be rebuilt even if any k whole videos are missing. Roughly, each block
  needs at least `k × (largest per-video share of that block's symbols)` extra
  symbols, plus a safety margin.

### 7.6 Memory

Large files are processed one source block at a time, so memory use is about
one block, not the whole file. The largest block size is configurable
(default 64 MiB).

Because frames interleave blocks (§7.4) but blocks are encoded one at a time,
packets go through a **spool**: every packet has the same length, so each is
written at `seq × packet_len` as its block is encoded, and the video writer
then reads the spool in sequence order. Sets up to 64 MiB of packets spool in
memory; larger ones use a temporary file in the output folder (about the file
size plus repair overhead), deleted when encoding ends.

---

## 8. Frame codecs

> Follow-up work from the code review: [REVIEW_FIXES_SPEC.md](REVIEW_FIXES_SPEC.md)
> and [REVIEW_FIXES_TODO.md](REVIEW_FIXES_TODO.md). Where they change a rule
> below (§6.5, §11.4, §12.3, §13.4, §15), this document now describes the fixed
> behavior.

Two codecs exist. The **block grid (§8.3) is the default and main format**,
because it holds much more data per frame. The QR codec (§8.2) is the
baseline: simpler and already robust, used to compare against and as a
fallback (`--codec qr`). `simulate` (§11) showed the grid matching or beating
QR under every profile, at about 2.7× the payload rate
(`docs/notes/simulation-results.md`).

### 8.1 Trait

```rust
pub trait FrameCodec: Send + Sync {
    /// Codec settings, recorded in the manifest.
    fn params(&self) -> CodecParams;
    /// Largest frame record, in bytes, that one tile can hold.
    fn tile_capacity(&self) -> usize;
    /// Tile size in pixels, including any quiet zone.
    fn tile_size(&self) -> (u32, u32);
    /// Draw one frame record as a grayscale tile.
    fn render(&self, record: &[u8]) -> Result<GrayImage>;
    /// Find and decode every tile in a picture.
    /// Returns the raw bytes of each tile it could read.
    fn detect(&self, frame: &GrayImage) -> Vec<Vec<u8>>;
}
```

`detect` works on the whole video frame and finds every tile in it. Tile order
and position don't matter, because each frame record carries its own sequence
number.

### 8.2 `QrCodec` (baseline)

- **Making images:** the `qrcode` crate, in byte mode.
- **Reading images:** `rxing` is the main reader: it was more robust and
  about 15–25× faster than `rqrr` on damaged frames
  (`docs/notes/qr-decoder-eval.md`). `rqrr`, with extra thresholding and
  blank-and-retry rounds, is the fallback. Both are Cargo features, on by
  default. The default reader, `RxingWithFallback`, runs `rqrr` only when
  `rxing` finds fewer codes than the layout's slot count. The reader is a
  decode-side choice and isn't recorded in the manifest.
- **Settings:**
  - `version`: 1–40 (default 40)
  - `ecc`: L / M / Q / H (default M)
  - `module_px`: pixels per module (default 5)
  - `quiet_zone`: modules of white border (default 4)
- Strictly black and white, no gray.
- Tile size = `(17 + 4 × version + 2 × quiet_zone) × module_px` pixels square.

**Starting defaults (to be tuned with `simulate` and real uploads):**
1920×1080, version 40, ECC M, 5 px modules → tiles 925 px square, 2 tiles per
frame. Version 40-M holds 2331 bytes, so about 2297 bytes of symbol data per
tile.

**Rough throughput** at 30 fps with R = 2: 15 picture changes per second × 2
tiles × ~2.3 KB ≈ **69 KB/s**, about 250 MB per hour, before repair overhead.
This is a guess until tested.

### 8.3 `GridCodec` (main format)

One grid fills the whole video frame (layout `tiles = (1, 1)`), so a frame
holds one frame record. Only brightness is used; color isn't, because YouTube
keeps color at a quarter of the resolution.

#### 8.3.1 Settings (`CodecParams::Grid`)

| Setting | Default | Notes |
|---|---|---|
| `block_px` | 4 | Pixels per cell side. Needn't divide the width or height; leftover pixels form a white margin, split evenly. |
| `levels` | 2 | 2 = black/white, 1 bit per cell. 4 = four gray levels, 2 bits per cell. |
| `rs_parity` | 32 | Reed-Solomon parity bytes per 255-byte codeword: RS(255, 223) by default, repairing up to 16 bad bytes per codeword. Even, 2..=128. |

The frame size comes from `LayoutParams`; `GridCodec::new(params, (width,
height))`.

#### 8.3.2 Cell layout

The frame is divided into `C = floor(W / block_px)` × `R = floor(H /
block_px)` cells (480 × 270 at 1080p with 4 px cells). Coordinates below are
in cells, origin top-left.

- **Margin:** the outermost 2 cells on every side are white.
- **Finder markers:** in each of the 4 corners, just inside the margin, an
  8 × 8 area: a 7 × 7 QR-style finder (black 7 × 7 ring, white 5 × 5 ring,
  black 3 × 3 center) plus a 1-cell white separator on its inner sides.
- **Timing and calibration border:** a 1-cell line just inside the margin on
  all four sides, between the finder areas. Along each line the cells cycle
  through the levels `0, 1, …, levels−1, 0, 1, …` (for 2 levels:
  black, white, black, …). It's used to correct cell positions and to measure
  what each level looks like after compression.
- **Data area:** every other cell, read row by row, left to right, top to
  bottom.

#### 8.3.3 Levels

- 2 levels: bit 1 = black (0), bit 0 = white (255).
- 4 levels: brightness 0, 85, 170, 255, Gray-coded so neighboring levels
  differ in one bit: bits `00` → 255, `01` → 170, `11` → 85, `10` → 0.

#### 8.3.4 Bytes, Reed-Solomon, interleaving

1. Data capacity in bits = data cells × bits per cell. Whole bytes:
   `B = floor(bits / 8)`.
2. `n = floor(B / 255)` codewords, each with `k = 255 − rs_parity` data
   bytes. Leftover cells are white and ignored.
3. Tile payload = 2-byte little-endian length, then the frame record, padded
   with zeros to `n × k` bytes. So `tile_capacity = n × k − 2`.
4. The payload is split into `n` chunks of `k` bytes; each becomes one
   codeword (`reed-solomon` crate, GF(2^8)).
5. **Interleaving:** byte `j` of codeword `i` goes to stream position
   `j × n + i`. Consecutive bytes, and so neighboring cells, belong to
   different codewords; a damaged patch touches many codewords a little.
6. Stream bits fill data cells in order, most significant bit first.

At 1080p with defaults this gives about 124,000 data cells, 61 codewords and
a capacity of about 13.6 KB per frame.

#### 8.3.5 Decoding

1. If the frame isn't the layout's size (downloaded at another resolution),
   rescale it to the layout's size first.
2. **Locate the finders:** search near each expected corner position (within
   a few cells) for the best match with the finder pattern, giving 4 center
   points.
3. **Map cells to pixels:** interpolate between the 4 finder centers
   (bilinear), so small shifts, scaling and skew are absorbed. Refine with
   the timing border if it measurably helps.
4. **Sample:** average the central part of each cell (about the middle half
   in each direction), avoiding edges blurred by compression.
5. **Calibrate:** from the timing border, measure the average brightness of
   each level; thresholds are the midpoints between neighboring levels.
   Use thresholds local to each region of the frame (e.g. from the nearest
   border segments) if that measurably helps, since compression changes
   brightness unevenly.
6. **Read** each cell as the nearest level, rebuild the byte stream,
   de-interleave, and correct each codeword. Optionally, mark bytes made of
   low-confidence cells (values near a threshold) as erasures, which
   Reed-Solomon can repair twice as many of; use only if it measurably helps.
7. If any codeword can't be corrected, the frame yields nothing; otherwise
   `detect` returns the one frame record (length prefix removed). The frame
   record's CRC is still checked afterwards (§5.2).

#### 8.3.6 Starting estimate

About 13.6 KB per frame × 15 picture changes per second (30 fps, R = 2) ≈
**200 KB/s, about 700 MB per video hour**, before RaptorQ overhead; roughly
twice that with 4 levels if it survives. QR gives about 69 KB/s. These are
guesses until `simulate` and real uploads confirm them.

---

## 9. Layout

### 9.1 Video frame

- Resolution: 1920×1080 (default) or 3840×2160.
- The background is white. Tiles are arranged in a grid, centered, with a
  margin of at least one tile quiet zone from the edges.
- Pixel format into ffmpeg: 8-bit grayscale. The encoder (H.264, `yuv420p`)
  uses brightness only; color is neutral.

### 9.2 Repeat count

Each picture is shown for `R` consecutive video frames (default R = 2). The
decoder doesn't depend on R. It reads every frame and discards repeats by
sequence number, which makes it immune to frame-rate changes.

### 9.3 Frame rate

Default 30 fps. Options: 24, 25, 30, 50, 60.

### 9.4 Splitting into videos

- Option `--max-duration` (default 60 min) and/or `--max-size` (bytes, using
  an estimate from the bitrate).
- Packets are split by sequence number into continuous ranges, one range per
  video, so each video's share of each source block is about equal (§7.4).
- Duration and size are converted into a packet budget per video (frames ×
  tiles ÷ repeat, minus lead-in, periodic manifest and lead-out frames). The
  number of videos is the smallest N that keeps every video within both
  limits; packets are then divided as evenly as possible, so the parts have
  about equal length rather than N−1 full parts and one short one.
- `--videos N` forces exactly N parts instead (mutually exclusive with the
  limits above). The defaults apply only when none of these is given.
- `--max-size` accepts units (`500M`, `2G`); `--max-duration` accepts `90s`,
  `45m`, `1h30m`. The size check uses an estimated bitrate, so it is
  approximate; the encode report gives actual sizes
  (0.35 bits per pixel per distinct picture, rounded up from a measured
  0.24 at 1080p, so videos tend to come out smaller than the limit). Both
  limits may be given; the stricter one decides.
- Each video has its own lead-in, periodic manifest repeats and lead-out
  (§6.4), so its picture count is `lead_in + data + manifest_cycle ×
  ⌊(data − 1) / interval⌋ + lead_out`, with a manifest cycle that grows
  slightly with the number of videos (each lists its `VideoPlan`). The packet
  budget is computed from this formula by `Timeline` in the library.
- If the encode fails or is cancelled part-way, the videos already written
  by that run are removed.
- Output file names: `<stem>.df2v.<kk>of<NN>.mp4`, e.g.
  `report.df2v.01of03.mp4`, with `kk`/`NN` zero-padded to the width of N
  (at least 2 digits). A single video is named `<stem>.df2v.mp4`. With
  `--no-name`, `<stem>` is `df2v-<set_id hex>` (§6.5).
- The decoder **does not** rely on file names. Everything comes from the
  content.

---

## 10. Video input and output

### 10.1 Requirements

- `ffmpeg` and `ffprobe` must be on `PATH`, or given with `--ffmpeg` /
  `DF2V_FFMPEG`.
- On startup, `df2v` checks they exist and the version is new enough. If not, it
  stops with a clear message.

### 10.2 Writing (for upload)

Raw grayscale frames are sent to ffmpeg's stdin:

```
ffmpeg -f rawvideo -pix_fmt gray -s WxH -r FPS -i - \
       -c:v libx264 -preset medium -crf 16 -pix_fmt yuv420p \
       -g <FPS/2> -bf 2 -movflags +faststart out.mp4
```

The keyframe interval (`-g`) of half the frame rate follows YouTube's upload
recommendations. CRF, preset, and the keyframe interval can be overridden.

### 10.3 Reading (downloaded videos)

```
ffmpeg -i in.mp4 -f rawvideo -pix_fmt gray -vsync 0 -
```

Frames are read at their native resolution, one `W×H` buffer at a time.
`ffprobe` supplies the resolution and frame count for progress reporting.
Detection runs in parallel (rayon), with a bounded queue so memory stays
limited.

### 10.4 Traits

```rust
pub trait VideoWriter { fn write_frame(&mut self, f: &GrayImage) -> Result<()>; fn finish(self: Box<Self>) -> Result<()>; }
pub trait VideoReader: Iterator<Item = Result<GrayImage>> { fn info(&self) -> &VideoInfo; }
```

Tests can use an in-memory version that skips ffmpeg entirely.

---

## 11. Simulation and tuning

### 11.1 `simulate`

Runs the full loop on the local machine: encode → recompress with settings
that imitate YouTube → decode → compare. It reports detailed statistics.

### 11.2 Profiles

| Profile | What it does |
|---|---|
| `clean` | No recompression; checks the pipeline itself. |
| `yt-1080p-avc` | H.264 at about 4 Mbit/s, 1080p. |
| `yt-1080p-vp9` | VP9 at about 2.5 Mbit/s, 1080p. |
| `yt-720p` | Scale down to 720p and back up, then VP9. |
| `harsh` | Low bitrate, scaling, plus frame-rate change from 30 to 25 fps. |

These bitrates are **starting assumptions**. Adjust them after comparing with
real uploads (§11.3). On these noise-like frames libvpx overshoots its target
badly (about 10 Mbit/s for a 2.5 Mbit/s target, even with two-pass encoding
about 4 Mbit/s), so the VP9 profiles are gentler than their names say. Each
profile result reports the target and the actual bitrate, and `simulate`
warns when the actual one is more than 1.5× the target. Profiles live in a data table, not scattered through the
code, so adding or adjusting one is easy.

### 11.3 Calibrating against YouTube

A short manual procedure in the docs: upload a test video, download it with
`yt-dlp` in the best format, run `df2v decode --stats`, and compare the error
rates with the matching simulation profile.

### 11.4 Statistics reported

- video frames read; tiles found; tiles decoded
- frame records rejected (CRC failure, bad header, wrong set)
- unique packets per source block versus how many are needed
- **recovery margin**: the smallest, over all blocks, of
  (received − needed) / needed
- success or failure, SHA-256 match
- payload throughput (bytes per second of video)
- `--sweep`: try several settings (module size, ECC, R) and print a table
  Each QR candidate gets its own automatic tile grid, fitted exactly as a
  direct encode with those settings would (smaller tiles give more per
  frame); the table and ranking show the resolved grid. Library callers can
  instead keep an explicit tile count for every candidate
  (`SweepLayout::Explicit`).

---

## 12. Library API (`df2v-core`)

### 12.1 Operations

```rust
pub fn encode(
    input: &Path,
    out_dir: &Path,
    opts: &EncodeOptions,
    progress: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<EncodeReport>;

// Same, with a caller-supplied video writer factory (tests, other backends).
pub fn encode_with(input, out_dir, opts, factory: &mut WriterFactory, progress, cancel)
    -> Result<EncodeReport>;

pub struct Decoder { /* manifest, per-block RaptorQ decoders, stats, partial output */ }
impl Decoder {
    // DecodeOptions holds the output path (-o) or output folder, force,
    // restore_metadata, threads.
    pub fn new(opts: DecodeOptions) -> Result<Self>;
    pub fn open_work_dir(dir: &Path, opts: DecodeOptions) -> Result<Self>;   // resume (M8)
    pub fn add_video(&mut self, video: &Path, progress: &dyn ProgressSink, cancel: &CancelToken) -> Result<AddVideoReport>;
    pub fn add_video_with(&mut self, reader: Box<dyn VideoReader + Send>, path: &Path, progress, cancel) -> Result<AddVideoReport>;
    pub fn status(&self) -> DecodeStatus;
    pub fn finish(self, progress: &dyn ProgressSink) -> Result<DecodeReport>;
}

// Rebuilt blocks are written straight into a temporary file next to the
// output as they're decoded; `finish` verifies the SHA-256, renames it into
// place and restores metadata.

pub fn inspect(video: &Path, opts: &InspectOptions, progress: &dyn ProgressSink, cancel: &CancelToken) -> Result<InspectReport>;
pub fn inspect_with(reader: Box<dyn VideoReader + Send>, opts, progress, cancel) -> Result<InspectReport>;

pub fn simulate(input: &Path, opts: &SimulateOptions, progress: &dyn ProgressSink, cancel: &CancelToken) -> Result<SimulateReport>;
```

### 12.2 Incremental, resumable decoding

- With a work directory, the `Decoder` saves the manifest and every unique
  packet it has received. A later run picks up where it left off, so videos can
  be decoded over several sessions.
- Work directory contents: `manifest.bin` (the manifest, postcard, as in the
  videos), `packets.log` (each unique packet as its raw frame-record bytes,
  appended in arrival order; every record has its own CRC-32, so on reopen a
  torn or corrupt tail is dropped and the rest is kept), `index.json` (format
  version, `set_id`, videos seen) and `.lock`. The log is fsynced after each
  video. Only packets of the stored set are logged; duplicates are counted,
  not stored twice. A video of another set is refused with an error.
- The `.lock` file (created exclusively, removed on drop) keeps a second
  process out of the folder; a lock left by a process that no longer exists
  is taken over (Linux). `Decoder::work_dir_status(dir)` reads the folder
  without a lock, writes nothing and needs no ffmpeg.
- The work directory is kept after the output is written, unless
  `clean_work_dir` (`--clean`) is set; it is then deleted only after the
  file is written and its SHA-256 verified.
- `DecodeStatus` includes: whether the manifest is known; the file info;
  per-block received and needed counts; videos seen and not seen; whether the
  file can be rebuilt now.

### 12.3 Progress and cancellation

```rust
pub enum Stage { Hashing, Fec, Rendering, Writing, Reading, Detecting, Rebuilding, Verifying }

pub enum Event {
    StageStarted { stage: Stage, total: Option<u64> },
    Progress     { stage: Stage, done: u64, total: Option<u64> },
    StageFinished{ stage: Stage },
    VideoStarted { index: Option<u16>, path: PathBuf },
    Warning      { message: String },
}

pub trait ProgressSink: Send + Sync { fn event(&self, e: Event); }

#[derive(Clone)] pub struct CancelToken(Arc<AtomicBool>);
```

`Event` implements serde, so a frontend can forward it as JSON (Tauri events,
MCP progress notifications). A cancelled operation returns
`Error::Cancelled` and removes partial output files. Cancellation is also
honored while blocked on a video process: `VideoWriter` and `VideoReader`
have a `set_cancel` hook, and the ffmpeg backends kill and reap their child
as soon as the token fires, so a blocked pipe read, pipe write or process wait
returns `Cancelled` without a second Ctrl-C. The token is checked before an
output is published.

### 12.4 Errors

A `thiserror` enum in the core, including: `Io`, `FfmpegNotFound`,
`FfmpegFailed { stderr_tail }`, `InvalidInput`, `ManifestMissing`,
`Incomplete(DecodeStatus)`, `IntegrityMismatch { expected, actual }`,
`IncompatibleSet`, `Cancelled`. The CLI uses `anyhow` on top.

---

## 13. CLI (`df2v`)

### 13.1 Commands

```
df2v encode <FILE> [-o DIR] [--codec grid|qr] [--resolution 1080p|2160p]
                   [--fps N] [--repeat N] [--repair PCT]
                   [--survive-lost-videos K] [--max-duration DUR] [--max-size SIZE]
                   [--videos N] [--no-name]
                   [--qr-version N] [--qr-ecc L|M|Q|H] [--module-px N]
                   [--crf N] [--preset NAME]

df2v decode [<VIDEO>...] [-o FILE] [--work-dir DIR [--clean]] [--stats] [--force]
                         [--no-restore-metadata]

df2v status --work-dir DIR      # manifest, videos seen/missing, per-block
                                # shortfall, can it be rebuilt now (--json: DecodeStatus)

df2v inspect <VIDEO> [--frames N]        # read only the start unless --frames all

df2v simulate <FILE> [--profile NAME]... [--sweep] [encode options]
```

### 13.2 Shared options

- `--json`: print the report struct as JSON on stdout; send human messages to
  stderr; no progress bars.
- `-q` / `-v`: less or more output.
- `--ffmpeg PATH`: where ffmpeg is.
- `--threads N`

### 13.3 Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | General error |
| 2 | Bad command-line usage |
| 3 | Not finished: more videos or frames needed (status is printed) |
| 4 | Integrity failure: the file was rebuilt but the SHA-256 doesn't match |
| 130 | Cancelled (Ctrl-C) |

With `--work-dir`, `decode` adds the given videos to the work directory (not
all of them are needed), then writes the output if the set is complete, or
prints what is missing and exits 3. With `--work-dir` and no videos it only
finishes from what the directory holds. `--clean` deletes the work directory
after a verified write.

### 13.4 Output safety

- `decode` writes to a temporary file in the target folder and renames it only
  after the SHA-256 check passes.
- `encode` writes each video to a staging file beside its destination. It
  publishes the video only after the writer has finished and a cancellation
  check has passed. A failed or cancelled run deletes only its own staging
  files and never touches an existing destination.
- It never overwrites an existing file without `--force`. Without `--force`,
  publication is no-clobber, so a file created during encoding is not
  overwritten.
- The file name from the manifest is cleaned: directory parts and characters
  not allowed in file names are removed.
- Without `-o`, the output goes in the current folder under the cleaned
  manifest name, or `df2v-<set_id hex>.bin` if the name was withheld (§6.5).
- Modified time and permissions are restored after the rename (§6.5).

---

## 14. Future frontends and features

The core API (§12) is the only thing frontends use.

| Frontend | Notes |
|---|---|
| **TUI** (`df2v-tui`, ratatui) | Shows `ProgressSink` events live and `DecodeStatus` as a per-block map. |
| **Tauri** (`df2v-tauri`) | Commands call the core inside `spawn_blocking`; events are forwarded as Tauri events; a cancel button sets the `CancelToken`. |
| **MCP** (`df2v-mcp`, rmcp) | Tools: `encode`, `decode`, `status`, `inspect`, `simulate`. Arguments and results are the serde option and report structs. Progress becomes MCP progress notifications. |

Possible later features: compression with zstd before encoding; encryption with
`age`; the GridCodec with 4 brightness levels; built-in ffmpeg bindings; GPU
detection; several files in one set.

---

## 15. Testing

- **Unit:** frame record round trip and CRC rejection; manifest serialization
  and splitting; FEC rebuilding with random loss below and above the limit;
  transmission order properties; file-name cleaning.
- **Codec:** render → detect on clean images; with Gaussian blur, JPEG
  compression, scaling, and added noise (using the `image` crate) for quick
  checks without ffmpeg.
- **Property tests** (`proptest`): random payloads and random loss patterns.
- **Integration:** full encode → decode through ffmpeg with the `clean` and
  `yt-1080p-avc` profiles on small fixture files. Skipped with a clear message
  when ffmpeg isn't installed.
- **Cancellation:** synchronized tests cancel encoding during lead-in, data,
  lead-out and finalization; decoding during reads; and a transcode while its
  child process is blocked. They check `Error::Cancelled`, CLI exit 130, removal
  of partial files, preservation of existing destinations, and reaping of child
  processes. Fixture waits are bounded, so a broken implementation fails
  instead of hanging.
- **Metadata regression:** a read-only (`0o444`) input round trip, run as an
  ordinary user (the test skips itself under root, which would hide the bug).
- **Sweep consistency:** QR sweep candidates give the same tile layout and
  throughput as direct simulations with the same settings.
- **CI:** `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`; a
  separate job with ffmpeg installed for the `--include-ignored` tests; and an
  exact-minimum job (`msrv`) that builds and tests the locked workspace on the
  declared Rust minimum (1.90), including the `rxing`-only and `rqrr`-only reader
  configurations.

---

## 16. Dependencies (planned)

| Purpose | Crate |
|---|---|
| QR generation / detection | `qrcode`, `rxing` (main), `rqrr` (fallback) |
| Images | `image` |
| FEC | `raptorq` |
| Reed-Solomon (GridCodec) | `reed-solomon` or similar, chosen at that milestone |
| Hashing / checksums | `sha2`, `crc32fast` |
| Serialization | `serde`, `postcard`, `serde_json` |
| Errors | `thiserror` (core), `anyhow` (CLI) |
| Parallelism | `rayon` |
| CLI | `clap` (derive), `indicatif`, `ctrlc` |
| Testing | `proptest`, `tempfile` |

---

## 17. Open questions

1. Are the starting QR defaults (version 40, ECC M, 5 px, 2 tiles) the best
   choice after testing? Bigger or smaller versions with more tiles might do
   better.
2. ~~Is `rqrr` robust enough, or is `rxing` needed?~~ Resolved: `rxing` is
   the main reader, `rqrr` the fallback (§8.2). Re-check on real YouTube
   video in M9.
3. What are YouTube's actual bitrates and processing for these videos at 1080p
   and 4K? (Answered by §11.3.)
4. Should the encoder choose the repair ratio automatically from simulation
   results?
5. Should 4K be the default if it gives a much higher bitrate on YouTube?
6. Grid: which `block_px`, `levels` and `rs_parity` survive YouTube best, and
   at 4K, is a smaller cell (relative to the frame) worth it?
