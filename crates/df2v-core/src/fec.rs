//! RaptorQ error correction across frames (SPEC §7).
//!
//! This module is pure: no file I/O, no video, no frame records. It offers
//!
//! * [`FecPlan`]: the block layout derived from the file length, symbol size,
//!   maximum block size and repair ratio (SPEC §7.2, §7.6), convertible to and
//!   from [`FecParams`] (SPEC §6.1);
//! * [`encode_block`]: per-block encoding into serialized packets (SPEC §7.3);
//! * [`FecPlan::transmission_order`]: the packet order (SPEC §7.4);
//! * [`plan_survive_lost_videos`]: repair sizing for `--survive-lost-videos`
//!   (SPEC §7.5, §9.4);
//! * [`FecDecoder`]: an incremental, order-independent decoder.
//!
//! # Design decisions
//!
//! * Sub-blocks are not used (`N = 1`) and the symbol alignment is 8 bytes.
//! * The per-block repair count is `ceil(K_b * permille / 1000)`, so a plan is
//!   fully determined by the OTI plus `repair_ratio_permille`; the decoder side
//!   rebuilds it from [`FecParams`] and cross-checks the stored totals.
//! * The OTI source-block count is a `u8` in RFC 6330, so at most **255**
//!   blocks are supported (not 256), and a block holds at most 56403 source
//!   symbols.
//! * An empty file is encoded as one block with a single zero-filled source
//!   symbol (K = 1) and `transfer_length = 0`; it round-trips to zero bytes.
//! * The last source block of a file is zero padded to a whole number of
//!   symbols; [`DecodedBlock::data`] is trimmed to the real length.

use std::collections::HashSet;
use std::ops::Range;

use raptorq::{
    EncodingPacket, ObjectTransmissionInformation, SourceBlockDecoder, SourceBlockEncoder,
};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::params::FecParams;

/// Required symbol alignment (`Al`) in bytes (SPEC §7.2).
pub const SYMBOL_ALIGNMENT: u16 = 8;
/// Size of the serialized payload ID in front of each symbol (SPEC §7.3).
pub const PAYLOAD_ID_LEN: usize = 4;
/// Largest number of source symbols RaptorQ allows in one block (RFC 6330).
pub const MAX_SYMBOLS_PER_BLOCK: u32 = 56_403;
/// Largest number of source blocks (the OTI field is a `u8`).
pub const MAX_SOURCE_BLOCKS: u32 = 255;
/// Largest transfer length RaptorQ accepts (RFC 6330 errata 5548).
const MAX_TRANSFER_LENGTH: u64 = 942_574_504_275;
/// Encoding symbol IDs are 24 bits wide.
const MAX_ESI: u64 = (1 << 24) - 1;
/// Default per-block safety margin, in symbols, for `--survive-lost-videos`.
pub const DEFAULT_SURVIVE_MARGIN: u32 = 4;

/// Repair symbols for a block of `k` source symbols at `permille` (SPEC §7.5).
fn repair_for(k: u32, permille: u16) -> u32 {
    (u64::from(k) * u64::from(permille)).div_ceil(1000) as u32
}

/// Block layout and repair counts for one file (SPEC §7.2, §7.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FecPlan {
    file_len: u64,
    symbol_size: u16,
    repair_permille: u16,
    num_blocks: u16,
    /// Source symbols of the smaller blocks (`floor(Kt / Z)`).
    base_k: u32,
    /// The first `extra` blocks hold `base_k + 1` symbols.
    extra: u32,
}

/// Position of one packet in the plan: block and symbol index within the block.
///
/// `index < K` is a source symbol; `index >= K` is repair symbol `index - K`
/// (its encoding symbol ID is `index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PacketRef {
    pub block: u16,
    pub index: u32,
}

impl FecPlan {
    /// Plans the blocks for a file of `file_len` bytes (SPEC §7.2, §7.6).
    ///
    /// `symbol_size` must be a non-zero multiple of [`SYMBOL_ALIGNMENT`];
    /// `max_block_bytes` caps the size of one source block (must hold at least
    /// one symbol); `repair_permille` is the repair overhead in thousandths.
    /// Fails with `InvalidInput` for bad parameters and `Fec` when the file
    /// cannot be represented within RaptorQ limits.
    pub fn new(
        file_len: u64,
        symbol_size: u16,
        max_block_bytes: u64,
        repair_permille: u16,
    ) -> Result<Self> {
        if symbol_size == 0 || !symbol_size.is_multiple_of(SYMBOL_ALIGNMENT) {
            return Err(Error::InvalidInput(format!(
                "symbol size {symbol_size} must be a non-zero multiple of {SYMBOL_ALIGNMENT}"
            )));
        }
        if file_len > MAX_TRANSFER_LENGTH {
            return Err(Error::InvalidInput(format!(
                "file of {file_len} bytes exceeds the RaptorQ limit"
            )));
        }
        let t = u64::from(symbol_size);
        let k_max = (max_block_bytes / t).min(u64::from(MAX_SYMBOLS_PER_BLOCK));
        if k_max == 0 {
            return Err(Error::InvalidInput(format!(
                "max block size {max_block_bytes} B is smaller than one symbol ({symbol_size} B)"
            )));
        }
        let kt = file_len.div_ceil(t).max(1);
        let z = kt.div_ceil(k_max);
        if z > u64::from(MAX_SOURCE_BLOCKS) {
            return Err(Error::Fec(format!(
                "file needs {z} source blocks; at most {MAX_SOURCE_BLOCKS} are supported \
                 (raise the block size or the symbol size)"
            )));
        }
        let plan = Self::from_layout(file_len, symbol_size, z as u16, kt, repair_permille);
        plan.check_esi_range()?;
        Ok(plan)
    }

    fn from_layout(file_len: u64, symbol_size: u16, z: u16, kt: u64, permille: u16) -> Self {
        let z64 = u64::from(z);
        FecPlan {
            file_len,
            symbol_size,
            repair_permille: permille,
            num_blocks: z,
            base_k: (kt / z64) as u32,
            extra: (kt % z64) as u32,
        }
    }

    fn check_esi_range(&self) -> Result<()> {
        let n = u64::from(self.block_source_symbols(0)) + u64::from(self.block_repair_symbols(0));
        if n > MAX_ESI {
            return Err(Error::Fec(format!(
                "repair ratio too high: {n} symbols per block exceeds the 24-bit symbol ID"
            )));
        }
        Ok(())
    }

    /// Rebuilds the plan on the decode side from the manifest's [`FecParams`].
    ///
    /// Fails with `Fec` when the OTI is unusable or the stored totals do not
    /// match the layout derived from it.
    pub fn from_params(p: &FecParams) -> Result<Self> {
        let oti = ObjectTransmissionInformation::deserialize(&p.oti);
        let t = oti.symbol_size();
        if t == 0
            || !t.is_multiple_of(SYMBOL_ALIGNMENT)
            || u16::from(oti.symbol_alignment()) != SYMBOL_ALIGNMENT
        {
            return Err(Error::Fec(format!("unsupported OTI symbol layout (T={t})")));
        }
        if oti.sub_blocks() != 1 {
            return Err(Error::Fec("unsupported OTI: sub-blocks != 1".into()));
        }
        let z = oti.source_blocks();
        if z == 0 || t != p.symbol_size || u16::from(z) != p.source_blocks {
            return Err(Error::Fec("OTI disagrees with the FEC parameters".into()));
        }
        let len = oti.transfer_length();
        if len > MAX_TRANSFER_LENGTH {
            return Err(Error::Fec("OTI transfer length out of range".into()));
        }
        let kt = len.div_ceil(u64::from(t)).max(1);
        if kt < u64::from(z) || kt.div_ceil(u64::from(z)) > u64::from(MAX_SYMBOLS_PER_BLOCK) {
            return Err(Error::Fec("OTI block layout out of range".into()));
        }
        let plan = Self::from_layout(len, t, u16::from(z), kt, p.repair_ratio_permille);
        plan.check_esi_range()?;
        if u64::from(p.source_symbols) != plan.total_source_symbols()
            || u64::from(p.repair_symbols) != plan.total_repair_symbols()
        {
            return Err(Error::Fec(
                "FEC symbol totals do not match the OTI and repair ratio".into(),
            ));
        }
        Ok(plan)
    }

    /// The manifest parameters for this plan (SPEC §6.1).
    pub fn params(&self) -> FecParams {
        FecParams {
            oti: self.oti().serialize(),
            symbol_size: self.symbol_size,
            source_blocks: self.num_blocks,
            source_symbols: self.total_source_symbols() as u32,
            repair_symbols: self.total_repair_symbols() as u32,
            repair_ratio_permille: self.repair_permille,
        }
    }

    /// The RaptorQ object transmission information.
    pub fn oti(&self) -> ObjectTransmissionInformation {
        ObjectTransmissionInformation::new(
            self.file_len,
            self.symbol_size,
            self.num_blocks as u8,
            1,
            SYMBOL_ALIGNMENT as u8,
        )
    }

    /// Length of the file in bytes.
    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Symbol size in bytes (without the 4-byte payload ID).
    pub fn symbol_size(&self) -> u16 {
        self.symbol_size
    }

    /// Repair overhead in thousandths.
    pub fn repair_permille(&self) -> u16 {
        self.repair_permille
    }

    /// Number of source blocks.
    pub fn num_blocks(&self) -> usize {
        self.num_blocks as usize
    }

    /// Size in bytes of one serialized packet (payload ID + symbol).
    pub fn packet_len(&self) -> usize {
        PAYLOAD_ID_LEN + self.symbol_size as usize
    }

    /// Source symbols (K) in block `b`.
    pub fn block_source_symbols(&self, b: usize) -> u32 {
        self.base_k + u32::from((b as u32) < self.extra)
    }

    /// Repair symbols in block `b`.
    pub fn block_repair_symbols(&self, b: usize) -> u32 {
        repair_for(self.block_source_symbols(b), self.repair_permille)
    }

    /// Total packets (source + repair) of block `b`.
    pub fn block_packets(&self, b: usize) -> u32 {
        self.block_source_symbols(b) + self.block_repair_symbols(b)
    }

    /// Total source symbols over all blocks.
    pub fn total_source_symbols(&self) -> u64 {
        (0..self.num_blocks())
            .map(|b| u64::from(self.block_source_symbols(b)))
            .sum()
    }

    /// Total repair symbols over all blocks.
    pub fn total_repair_symbols(&self) -> u64 {
        (0..self.num_blocks())
            .map(|b| u64::from(self.block_repair_symbols(b)))
            .sum()
    }

    /// Total packets over all blocks.
    pub fn total_packets(&self) -> u64 {
        self.total_source_symbols() + self.total_repair_symbols()
    }

    /// Byte range of the file that block `b` covers (the caller slices the
    /// file with this). The last block is clipped to the file length, so it may
    /// be shorter than `K * symbol_size`; the empty file yields `0..0`.
    pub fn block_byte_range(&self, b: usize) -> Range<u64> {
        let t = u64::from(self.symbol_size);
        let b32 = b as u32;
        let start_sym = u64::from(b32) * u64::from(self.base_k) + u64::from(b32.min(self.extra));
        let end_sym = start_sym + u64::from(self.block_source_symbols(b));
        (start_sym * t).min(self.file_len)..(end_sym * t).min(self.file_len)
    }

    /// The transmission order of all packets (SPEC §7.4).
    ///
    /// Algorithm. Within block `b` with `n = K + R` packets, repair symbol `j`
    /// (0-based, `j < R`) takes local slot `floor((2j+1) * n / (2R))`; the
    /// remaining slots take source symbols `0..K` in order. This spreads the
    /// repair symbols evenly (each at the middle of its `n/R`-wide stretch).
    /// Local slot `i` of block `b` gets the normalized time `(2i+1) / (2n)`;
    /// the global order sorts all packets by this time, ties broken by block
    /// number. For equal-sized blocks every time is shared by all blocks, so
    /// the stream is an exact round robin (block 0, 1, ..., Z-1, 0, 1, ...).
    /// Blocks that differ by one symbol interleave proportionally and the
    /// shorter block simply finishes slightly earlier.
    pub fn transmission_order(&self) -> Vec<PacketRef> {
        struct Item {
            num: u64,
            den: u64,
            block: u16,
            index: u32,
        }
        let mut items: Vec<Item> = Vec::with_capacity(self.total_packets() as usize);
        for b in 0..self.num_blocks() {
            let k = self.block_source_symbols(b);
            let r = u64::from(self.block_repair_symbols(b));
            let n = u64::from(self.block_packets(b));
            let mut next_repair = 0u64;
            let mut next_source = 0u32;
            for slot in 0..n {
                let repair_slot = next_repair < r && (2 * next_repair + 1) * n / (2 * r) == slot;
                let index = if repair_slot {
                    next_repair += 1;
                    k + (next_repair - 1) as u32
                } else {
                    next_source += 1;
                    next_source - 1
                };
                items.push(Item {
                    num: 2 * slot + 1,
                    den: 2 * n,
                    block: b as u16,
                    index,
                });
            }
        }
        items.sort_unstable_by(|a, b| {
            (a.num * b.den)
                .cmp(&(b.num * a.den))
                .then(a.block.cmp(&b.block))
                .then(a.index.cmp(&b.index))
        });
        items
            .into_iter()
            .map(|i| PacketRef {
                block: i.block,
                index: i.index,
            })
            .collect()
    }
}

/// Encodes one source block into serialized packets (SPEC §7.3, §7.6).
///
/// `data` must be exactly the bytes of [`FecPlan::block_byte_range`]. The
/// result is indexed by symbol index within the block (`0..K` source, then
/// repair), matching [`PacketRef::index`]. Each element is the 4-byte payload
/// ID followed by `symbol_size` bytes.
pub fn encode_block(plan: &FecPlan, block: usize, data: &[u8]) -> Result<Vec<Vec<u8>>> {
    if block >= plan.num_blocks() {
        return Err(Error::Fec(format!("block {block} out of range")));
    }
    let range = plan.block_byte_range(block);
    if data.len() as u64 != range.end - range.start {
        return Err(Error::InvalidInput(format!(
            "block {block} needs {} bytes, got {}",
            range.end - range.start,
            data.len()
        )));
    }
    let k = plan.block_source_symbols(block);
    let mut padded = data.to_vec();
    padded.resize(k as usize * plan.symbol_size as usize, 0);
    let encoder = SourceBlockEncoder::new(block as u8, &plan.oti(), &padded);
    let mut out: Vec<Vec<u8>> = encoder
        .source_packets()
        .iter()
        .map(|p| p.serialize())
        .collect();
    out.extend(
        encoder
            .repair_packets(0, plan.block_repair_symbols(block))
            .iter()
            .map(|p| p.serialize()),
    );
    Ok(out)
}

/// Encodes a whole in-memory object and returns all packets in transmission
/// order. Convenience for small inputs and tests.
pub fn encode_object(plan: &FecPlan, data: &[u8]) -> Result<Vec<Vec<u8>>> {
    if data.len() as u64 != plan.file_len() {
        return Err(Error::InvalidInput(
            "data length differs from the plan".into(),
        ));
    }
    let mut blocks = Vec::with_capacity(plan.num_blocks());
    for b in 0..plan.num_blocks() {
        let r = plan.block_byte_range(b);
        blocks.push(encode_block(
            plan,
            b,
            &data[r.start as usize..r.end as usize],
        )?);
    }
    Ok(plan
        .transmission_order()
        .into_iter()
        .map(|p| std::mem::take(&mut blocks[p.block as usize][p.index as usize]))
        .collect())
}

/// Splits `total` packets into `videos` contiguous sequence ranges of nearly
/// equal size (the first `total % videos` ranges are one packet longer;
/// SPEC §9.4).
pub fn split_into_videos(total: u64, videos: u32) -> Vec<Range<u64>> {
    let v = u64::from(videos.max(1));
    let (base, extra) = (total / v, total % v);
    let mut start = 0;
    (0..v)
        .map(|i| {
            let len = base + u64::from(i < extra);
            let r = start..start + len;
            start += len;
            r
        })
        .collect()
}

/// True when every block keeps at least `K + margin` packets after the `k`
/// worst-case videos (per block) are lost. `order` is the transmission order
/// and `videos` its split into contiguous ranges.
pub fn survives_video_loss(
    plan: &FecPlan,
    order: &[PacketRef],
    videos: &[Range<u64>],
    k: usize,
    margin: u32,
) -> bool {
    let z = plan.num_blocks();
    let mut counts = vec![vec![0u32; videos.len()]; z];
    for (v, r) in videos.iter().enumerate() {
        for p in &order[r.start as usize..r.end as usize] {
            counts[p.block as usize][v] += 1;
        }
    }
    counts.iter_mut().enumerate().all(|(b, c)| {
        c.sort_unstable_by(|a, b| b.cmp(a));
        let lost: u64 = c.iter().take(k).map(|&x| u64::from(x)).sum();
        u64::from(plan.block_packets(b))
            >= lost + u64::from(plan.block_source_symbols(b)) + u64::from(margin)
    })
}

/// Result of [`plan_survive_lost_videos`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurvivePlan {
    pub plan: FecPlan,
    pub num_videos: u32,
    /// Contiguous sequence-number range of each video.
    pub videos: Vec<Range<u64>>,
}

/// Sizes the repair ratio for `--survive-lost-videos k` (SPEC §7.5).
///
/// Starting from `base_permille` it finds a repair ratio such that, after the
/// packets are split into `videos_for(total_packets)` contiguous, equally
/// sized videos, losing **any** `k` whole videos still leaves every block with
/// at least `K + margin` packets (the worst `k` videos per block are assumed
/// lost, which is stricter than "any k videos"). The video count may depend on
/// the total packet count (e.g. via `--max-duration`), which depends on the
/// repair ratio; each candidate ratio is evaluated self-consistently (plan,
/// then video count, then split), and the ratio is found by doubling plus
/// bisection, so the returned plan is always verified.
///
/// Assumptions: sequence numbers follow the transmission order from 0 with no
/// gaps (manifest frames are not counted), and every video carries each
/// packet at most once. `margin` is per block (see [`DEFAULT_SURVIVE_MARGIN`]).
/// Fails with `InvalidInput` if `k` is not smaller than the video count and
/// with `Fec` if even the largest ratio (65535 permille) is not enough.
pub fn plan_survive_lost_videos(
    file_len: u64,
    symbol_size: u16,
    max_block_bytes: u64,
    base_permille: u16,
    k: usize,
    margin: u32,
    videos_for: impl Fn(u64) -> u32,
) -> Result<SurvivePlan> {
    let eval = |permille: u16| -> Result<Option<SurvivePlan>> {
        let plan = FecPlan::new(file_len, symbol_size, max_block_bytes, permille)?;
        let nv = videos_for(plan.total_packets()).max(1);
        if k as u64 >= u64::from(nv) && k > 0 {
            return Err(Error::InvalidInput(format!(
                "cannot survive losing {k} of {nv} videos"
            )));
        }
        let videos = split_into_videos(plan.total_packets(), nv);
        let order = plan.transmission_order();
        Ok(
            survives_video_loss(&plan, &order, &videos, k, margin).then_some(SurvivePlan {
                plan,
                num_videos: nv,
                videos,
            }),
        )
    };
    if let Some(s) = eval(base_permille)? {
        return Ok(s);
    }
    // Exponential search for a passing ratio, then bisect between the last
    // failing and the first passing one.
    let (mut lo, mut hi, mut best) = (base_permille, base_permille, None);
    while best.is_none() {
        if hi == u16::MAX {
            return Err(Error::Fec(
                "cannot survive the requested video loss even at the maximum repair ratio".into(),
            ));
        }
        lo = hi;
        hi = (u32::from(hi.max(10)) * 2).min(u32::from(u16::MAX)) as u16;
        match eval(hi) {
            Ok(r) => best = r,
            // A ratio too large for the symbol ID space counts as failing.
            Err(Error::Fec(_)) => {
                return Err(Error::Fec(
                    "cannot survive the requested video loss within RaptorQ limits".into(),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        match eval(mid)? {
            Some(s) => {
                hi = mid;
                best = Some(s);
            }
            None => lo = mid,
        }
    }
    Ok(best.expect("a passing ratio was found"))
}

/// Result of feeding one packet to a [`FecDecoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    /// New unique packet; its block is not complete yet.
    Accepted,
    /// Duplicate packet, or its block was already rebuilt.
    Redundant,
    /// This packet completed its block.
    BlockDecoded(DecodedBlock),
}

/// A rebuilt source block, ready to be written out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedBlock {
    pub block: usize,
    /// Offset of `data` in the file.
    pub offset: u64,
    /// Block bytes, trimmed to the real length (no padding).
    pub data: Vec<u8>,
}

/// Per-block decoding progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockStatus {
    pub block: u16,
    /// Unique packets received for this block.
    pub received_unique: u32,
    /// Source symbols K: the minimum needed to try decoding.
    pub needed: u32,
    pub complete: bool,
}

/// Progress over all blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FecStatus {
    pub blocks: Vec<BlockStatus>,
    pub complete_blocks: u32,
    pub complete: bool,
}

struct BlockState {
    decoder: Option<SourceBlockDecoder>,
    seen: HashSet<u32>,
    received: u32,
    complete: bool,
}

/// Incremental RaptorQ decoder (SPEC §7, §12.2).
///
/// Accepts serialized packets in any order, ignores duplicates, and returns
/// each block as soon as it can be rebuilt. Decoding is attempted once K
/// unique packets of a block are present and retried with every further
/// unique packet, since RaptorQ may need a few extra symbols.
pub struct FecDecoder {
    plan: FecPlan,
    oti: ObjectTransmissionInformation,
    blocks: Vec<BlockState>,
}

impl FecDecoder {
    /// Creates a decoder from the manifest's FEC parameters.
    pub fn new(params: &FecParams) -> Result<Self> {
        Ok(Self::from_plan(FecPlan::from_params(params)?))
    }

    /// Creates a decoder from a plan.
    pub fn from_plan(plan: FecPlan) -> Self {
        let blocks = (0..plan.num_blocks())
            .map(|_| BlockState {
                decoder: None,
                seen: HashSet::new(),
                received: 0,
                complete: false,
            })
            .collect();
        FecDecoder {
            oti: plan.oti(),
            plan,
            blocks,
        }
    }

    /// The plan in use.
    pub fn plan(&self) -> &FecPlan {
        &self.plan
    }

    /// Feeds one serialized packet (payload ID + symbol).
    ///
    /// A wrong length is `Error::Format`; a block number outside the plan is
    /// `Error::Fec`.
    pub fn push_packet(&mut self, bytes: &[u8]) -> Result<PushOutcome> {
        if bytes.len() != self.plan.packet_len() {
            return Err(Error::Format(format!(
                "FEC packet is {} bytes, expected {}",
                bytes.len(),
                self.plan.packet_len()
            )));
        }
        let packet = EncodingPacket::deserialize(bytes);
        let sbn = usize::from(packet.payload_id().source_block_number());
        let esi = packet.payload_id().encoding_symbol_id();
        if sbn >= self.plan.num_blocks() {
            return Err(Error::Fec(format!(
                "packet for block {sbn}, but the file has {} blocks",
                self.plan.num_blocks()
            )));
        }
        let k = self.plan.block_source_symbols(sbn);
        let st = &mut self.blocks[sbn];
        if st.complete || !st.seen.insert(esi) {
            return Ok(PushOutcome::Redundant);
        }
        st.received += 1;
        let dec = st.decoder.get_or_insert_with(|| {
            SourceBlockDecoder::new(
                sbn as u8,
                &self.oti,
                u64::from(k) * u64::from(self.plan.symbol_size),
            )
        });
        match dec.decode([packet]) {
            Some(mut data) => {
                st.complete = true;
                st.decoder = None;
                st.seen = HashSet::new();
                let range = self.plan.block_byte_range(sbn);
                data.truncate((range.end - range.start) as usize);
                Ok(PushOutcome::BlockDecoded(DecodedBlock {
                    block: sbn,
                    offset: range.start,
                    data,
                }))
            }
            None => Ok(PushOutcome::Accepted),
        }
    }

    /// Per-block and overall status.
    pub fn status(&self) -> FecStatus {
        let blocks: Vec<BlockStatus> = self
            .blocks
            .iter()
            .enumerate()
            .map(|(b, s)| BlockStatus {
                block: b as u16,
                received_unique: s.received,
                needed: self.plan.block_source_symbols(b),
                complete: s.complete,
            })
            .collect();
        let complete_blocks = blocks.iter().filter(|b| b.complete).count() as u32;
        FecStatus {
            complete: complete_blocks as usize == blocks.len(),
            complete_blocks,
            blocks,
        }
    }

    /// True when every block has been rebuilt.
    pub fn is_complete(&self) -> bool {
        self.blocks.iter().all(|b| b.complete)
    }
}

/// Decodes a whole in-memory object from packets in any order. Convenience for
/// small inputs and tests; fails with `Error::Fec` when blocks are missing.
pub fn decode_object<I, P>(params: &FecParams, packets: I) -> Result<Vec<u8>>
where
    I: IntoIterator<Item = P>,
    P: AsRef<[u8]>,
{
    let mut dec = FecDecoder::new(params)?;
    let mut out = vec![0u8; dec.plan().file_len() as usize];
    for p in packets {
        if let PushOutcome::BlockDecoded(b) = dec.push_packet(p.as_ref())? {
            out[b.offset as usize..b.offset as usize + b.data.len()].copy_from_slice(&b.data);
        }
    }
    let st = dec.status();
    if st.complete {
        Ok(out)
    } else {
        Err(Error::Fec(format!(
            "only {} of {} blocks could be rebuilt",
            st.complete_blocks,
            st.blocks.len()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Small deterministic generator (splitmix64).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn data(len: usize, seed: u64) -> Vec<u8> {
        let mut r = Rng(seed);
        (0..len).map(|_| r.next() as u8).collect()
    }

    fn roundtrip(len: usize, t: u16, max_block: u64, permille: u16) {
        let d = data(len, len as u64 + 1);
        let plan = FecPlan::new(len as u64, t, max_block, permille).unwrap();
        let pk = encode_object(&plan, &d).unwrap();
        assert_eq!(pk.len() as u64, plan.total_packets());
        assert!(pk.iter().all(|p| p.len() == plan.packet_len()));
        assert_eq!(decode_object(&plan.params(), &pk).unwrap(), d);
    }

    #[test]
    fn roundtrip_basic_shapes() {
        roundtrip(1000, 32, 1 << 20, 150); // single block
        roundtrip(5000, 16, 16 * 40, 150); // many blocks
        roundtrip(1003, 24, 24 * 10, 300); // not a multiple of symbol size
        roundtrip(1, 8, 1 << 20, 150);
        roundtrip(0, 8, 1 << 20, 150);
        roundtrip(0, 8, 1 << 20, 0);
        roundtrip(777, 8, 1 << 20, 0); // no repair at all
    }

    #[test]
    fn empty_file_is_one_zero_symbol_block() {
        let plan = FecPlan::new(0, 16, 1024, 150).unwrap();
        assert_eq!(plan.num_blocks(), 1);
        assert_eq!(plan.block_source_symbols(0), 1);
        assert_eq!(plan.block_byte_range(0), 0..0);
    }

    #[test]
    fn plan_params_roundtrip_and_validation() {
        let plan = FecPlan::new(10_000, 40, 40 * 50, 200).unwrap();
        assert!(plan.num_blocks() > 1);
        let p = plan.params();
        assert_eq!(p.source_blocks as usize, plan.num_blocks());
        assert_eq!(FecPlan::from_params(&p).unwrap(), plan);
        let mut bad = p.clone();
        bad.repair_symbols += 1;
        assert!(matches!(FecPlan::from_params(&bad), Err(Error::Fec(_))));
        // Byte ranges tile the file exactly.
        let mut pos = 0;
        for b in 0..plan.num_blocks() {
            let r = plan.block_byte_range(b);
            assert_eq!(r.start, pos);
            pos = r.end;
        }
        assert_eq!(pos, 10_000);
    }

    #[test]
    fn planning_rejects_bad_input() {
        assert!(matches!(
            FecPlan::new(10, 12, 1000, 100),
            Err(Error::InvalidInput(_))
        ));
        assert!(matches!(
            FecPlan::new(10, 0, 1000, 100),
            Err(Error::InvalidInput(_))
        ));
        assert!(matches!(
            FecPlan::new(10, 16, 8, 100),
            Err(Error::InvalidInput(_))
        ));
        // 256+ blocks needed.
        assert!(matches!(
            FecPlan::new(8 * 300, 8, 8, 100),
            Err(Error::Fec(_))
        ));
        assert!(FecPlan::new(8 * 255, 8, 8, 100).is_ok());
    }

    #[test]
    fn malformed_and_out_of_range_packets() {
        let plan = FecPlan::new(100, 8, 1 << 20, 100).unwrap();
        let mut dec = FecDecoder::from_plan(plan.clone());
        assert!(matches!(dec.push_packet(&[0; 5]), Err(Error::Format(_))));
        let mut p = vec![0u8; plan.packet_len()];
        p[0] = 7; // block 7 of 1
        assert!(matches!(dec.push_packet(&p), Err(Error::Fec(_))));
    }

    #[test]
    fn duplicates_ignored_and_status_reported() {
        let d = data(400, 9);
        let plan = FecPlan::new(400, 16, 16 * 10, 200).unwrap();
        let pk = encode_object(&plan, &d).unwrap();
        let mut dec = FecDecoder::from_plan(plan.clone());
        assert_eq!(dec.push_packet(&pk[0]).unwrap(), PushOutcome::Accepted);
        assert_eq!(dec.push_packet(&pk[0]).unwrap(), PushOutcome::Redundant);
        let st = dec.status();
        assert_eq!(st.blocks.iter().map(|b| b.received_unique).sum::<u32>(), 1);
        assert!(!st.complete);
        let json = serde_json::to_string(&st).unwrap();
        assert_eq!(serde_json::from_str::<FecStatus>(&json).unwrap(), st);
        for p in pk.iter().rev().chain(pk.iter()) {
            dec.push_packet(p).unwrap();
        }
        assert!(dec.is_complete());
    }

    /// Drops random packets from each block, up to `keep_extra` fewer than
    /// needed to leave K + `spare` in each block; returns surviving packets.
    fn lose_within_budget(
        plan: &FecPlan,
        pk: &[Vec<u8>],
        spare: u32,
        rng: &mut Rng,
    ) -> Vec<Vec<u8>> {
        let mut alive: Vec<Vec<usize>> = vec![vec![]; plan.num_blocks()];
        for (i, p) in pk.iter().enumerate() {
            alive[p[0] as usize].push(i);
        }
        let mut keep = vec![];
        for (b, v) in alive.iter_mut().enumerate() {
            let target = (plan.block_source_symbols(b) + spare) as usize;
            while v.len() > target.min(v.len()) {
                v.swap_remove(rng.below(v.len()));
            }
            keep.extend(v.iter().copied());
        }
        let mut out: Vec<Vec<u8>> = keep.into_iter().map(|i| pk[i].clone()).collect();
        for i in (1..out.len()).rev() {
            out.swap(i, rng.below(i + 1));
        }
        out
    }

    #[test]
    fn random_loss_below_budget_rebuilds_above_reports_incomplete() {
        let d = data(20_000, 5);
        let plan = FecPlan::new(20_000, 32, 32 * 100, 250).unwrap();
        let pk = encode_object(&plan, &d).unwrap();
        let mut rng = Rng(11);
        for _ in 0..3 {
            let kept = lose_within_budget(&plan, &pk, 3, &mut rng);
            assert_eq!(decode_object(&plan.params(), &kept).unwrap(), d);
        }
        // Far too much loss: fewer than K packets per block.
        let mut dec = FecDecoder::from_plan(plan.clone());
        for p in pk.iter().filter(|_| rng.below(10) < 4) {
            let _ = dec.push_packet(p).unwrap();
        }
        let st = dec.status();
        assert!(!st.complete);
        assert!(
            st.blocks
                .iter()
                .any(|b| !b.complete && b.received_unique < b.needed)
        );
        assert!(matches!(
            decode_object(&plan.params(), pk.iter().filter(|_| rng.below(10) < 4)),
            Err(Error::Fec(_))
        ));
    }

    #[test]
    fn order_is_permutation_round_robin_and_even() {
        let plan = FecPlan::new(32 * 400, 32, 32 * 100, 250).unwrap();
        assert_eq!(plan.num_blocks(), 4);
        let order = plan.transmission_order();
        assert_eq!(order.len() as u64, plan.total_packets());
        let mut sorted = order.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), order.len());
        for b in 0..plan.num_blocks() {
            let n = sorted.iter().filter(|p| p.block as usize == b).count();
            assert_eq!(n as u32, plan.block_packets(b));
            assert!(
                sorted
                    .iter()
                    .filter(|p| p.block as usize == b)
                    .all(|p| p.index < plan.block_packets(b))
            );
        }
        // Equal blocks: exact round robin.
        for (i, p) in order.iter().enumerate() {
            assert_eq!(p.block as usize, i % 4);
        }
        // Repair evenly spread: every window of 80 packets holds 16 of the
        // 125 packets per 25 repair slots of each block (20% repair), +-3.
        let is_repair = |p: &PacketRef| p.index >= plan.block_source_symbols(p.block as usize);
        for w in order.windows(80).step_by(7) {
            let r = w.iter().filter(|p| is_repair(p)).count();
            assert!((13..=19).contains(&r), "window repair count {r}");
        }
        // Each block keeps source symbols in order.
        let src: Vec<u32> = order
            .iter()
            .filter(|p| p.block == 0 && !is_repair(p))
            .map(|p| p.index)
            .collect();
        assert!(src.windows(2).all(|w| w[0] + 1 == w[1]));
    }

    #[test]
    fn order_with_unequal_blocks_interleaves() {
        let plan = FecPlan::new(8 * 1003, 8, 8 * 400, 100).unwrap();
        assert_eq!(plan.num_blocks(), 3);
        let order = plan.transmission_order();
        assert_eq!(order.len() as u64, plan.total_packets());
        // No block appears twice in a row while others still have packets
        // (checked on the first 3/4 of the stream).
        for w in order[..order.len() * 3 / 4].windows(3) {
            let mut bs: Vec<u16> = w.iter().map(|p| p.block).collect();
            bs.sort();
            bs.dedup();
            assert_eq!(bs.len(), 3);
        }
    }

    #[test]
    fn survive_lost_videos_every_combination() {
        let d = data(6000, 3);
        for (videos, k) in [(3u32, 1usize), (4, 1), (4, 2), (5, 2)] {
            let sp =
                plan_survive_lost_videos(6000, 16, 16 * 60, 100, k, DEFAULT_SURVIVE_MARGIN, |_| {
                    videos
                })
                .unwrap();
            let plan = &sp.plan;
            assert_eq!(sp.videos.len(), videos as usize);
            assert_eq!(sp.videos.last().unwrap().end, plan.total_packets());
            let pk = encode_object(plan, &d).unwrap();
            // All k-subsets of videos.
            for mask in 0u32..(1 << videos) {
                if mask.count_ones() as usize != k {
                    continue;
                }
                let kept = sp
                    .videos
                    .iter()
                    .enumerate()
                    .filter(|(v, _)| mask & (1 << v) == 0)
                    .flat_map(|(_, r)| pk[r.start as usize..r.end as usize].iter());
                assert_eq!(
                    decode_object(&plan.params(), kept).unwrap(),
                    d,
                    "videos={videos} k={k} lost mask={mask:b}"
                );
            }
        }
    }

    #[test]
    fn survive_depends_on_total_and_rejects_impossible() {
        // Video count grows with the packet count.
        let sp =
            plan_survive_lost_videos(20_000, 16, 16 * 100, 150, 1, 4, |n| (n / 400 + 2) as u32)
                .unwrap();
        assert_eq!(sp.num_videos as u64, sp.plan.total_packets() / 400 + 2);
        let order = sp.plan.transmission_order();
        assert!(survives_video_loss(&sp.plan, &order, &sp.videos, 1, 4));
        assert!(matches!(
            plan_survive_lost_videos(1000, 16, 1 << 20, 150, 2, 4, |_| 2),
            Err(Error::InvalidInput(_))
        ));
        // k = 0 keeps the base ratio.
        let sp = plan_survive_lost_videos(1000, 16, 1 << 20, 150, 0, 0, |_| 3).unwrap();
        assert_eq!(sp.plan.repair_permille(), 150);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]
        #[test]
        fn prop_rebuilds_within_budget(
            len in 0usize..3000,
            t in prop::sample::select(vec![8u16, 16, 24, 32]),
            blocks_hint in 1u64..6,
            permille in 300u16..800,
            seed in any::<u64>(),
        ) {
            let max_block = u64::from(t) * 30 * blocks_hint;
            let plan = FecPlan::new(len as u64, t, max_block, permille).unwrap();
            let d = data(len, seed);
            let pk = encode_object(&plan, &d).unwrap();
            let mut rng = Rng(seed);
            let kept = lose_within_budget(&plan, &pk, 3, &mut rng);
            prop_assert_eq!(decode_object(&plan.params(), &kept).unwrap(), d);
        }
    }
}
