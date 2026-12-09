use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeSet, io, rc::Rc};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
pub struct BlockRef {
    pub offset: u64,
    pub compressed: u32,
    pub expanded: u32,
}

impl BlockRef {
    pub fn check_within(self, [start, end]: [u64; 2], limit: usize) -> io::Result<()> {
        if self.offset < start
            || self.compressed == 0
            || self.expanded == 0
            || self.compressed as usize > limit
            || self.expanded as usize > limit
            || self
                .offset
                .checked_add(u64::from(self.compressed))
                .is_none_or(|last| last > end)
        {
            return Err(crate::invalid(
                "OGX block lies outside its range or size limit",
            ));
        }
        Ok(())
    }

    pub fn from_le_bytes(bytes: &[u8; 16]) -> Self {
        Self {
            offset: u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            compressed: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            expanded: u32::from_le_bytes(bytes[12..].try_into().unwrap()),
        }
    }

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.offset.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.compressed.to_le_bytes());
        bytes[12..].copy_from_slice(&self.expanded.to_le_bytes());
        bytes
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockKind {
    Directory,
    Index,
    Document,
}

pub trait BlockStore {
    /// Return compressed cached bytes without storage I/O.
    fn cached(&self, _block: BlockRef) -> Option<Vec<u8>> {
        None
    }

    /// A presence check that does not copy the compressed block.
    fn is_cached(&self, block: BlockRef) -> bool {
        self.cached(block).is_some()
    }

    fn expanded(&self, _block: BlockRef) -> Option<Rc<[u8]>> {
        None
    }

    fn remember_expanded(&self, _block: BlockRef, _bytes: Rc<[u8]>) {}

    /// A batch admitted by the request budget, in the order it will be consumed.
    fn prefetch(&self, _blocks: &[BlockRef]) {}

    /// A single physical read of the requested compressed range.
    fn fetch(&self, block: BlockRef) -> io::Result<Vec<u8>>;

    /// Whether this block can be read within the transport's current request.
    fn readable(&self, _block: BlockRef) -> bool {
        true
    }

    fn is_remote(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct IoUsage {
    pub physical_reads: usize,
    pub directory_reads: usize,
    pub index_reads: usize,
    pub document_reads: usize,
    pub remote_fetches: usize,
    pub cache_hits: usize,
    pub transferred_bytes: usize,
    pub expanded_bytes: usize,
    pub stages: usize,
}

#[derive(Clone)]
pub struct IoBudget {
    blocks: usize,
    transfer: usize,
    expanded: usize,
    stages: usize,
    document_slots: usize,
    posting_reserved: bool,
    usage: IoUsage,
    sections: Vec<[u64; 2]>,
}

impl IoBudget {
    pub fn new(blocks: usize, transfer: usize, expanded: usize, stages: usize) -> Self {
        Self {
            blocks,
            transfer,
            expanded,
            stages,
            document_slots: 0,
            posting_reserved: false,
            usage: IoUsage::default(),
            sections: Vec::new(),
        }
    }

    pub(crate) fn sections(&mut self, sections: &[[u64; 2]]) {
        self.sections = sections.to_vec();
    }

    pub(crate) fn child(&self, parent: BlockRef, child: BlockRef, limit: usize) -> io::Result<()> {
        if let Some(range) = self
            .sections
            .iter()
            .copied()
            .find(|range| parent.offset >= range[0] && parent.offset < range[1])
        {
            child.check_within(range, limit)?;
        } else {
            child.check_within([0, u64::MAX], limit)?;
        }
        Ok(())
    }

    /// Reserve one physical read and the maximum bytes of one document per result slot.
    pub fn reserve_documents(&mut self, slots: usize) -> bool {
        use crate::{DOCUMENT_EXPANDED_LIMIT, DOCUMENT_TRANSFER_LIMIT};
        let usage = self.usage;
        if slots > self.blocks.saturating_sub(usage.physical_reads)
            || slots
                > self.transfer.saturating_sub(usage.transferred_bytes) / DOCUMENT_TRANSFER_LIMIT
            || slots > self.expanded.saturating_sub(usage.expanded_bytes) / DOCUMENT_EXPANDED_LIMIT
        {
            return false;
        }
        self.document_slots = slots;
        true
    }

    pub(crate) fn reserve_posting(&mut self, reserve: bool) {
        self.posting_reserved = reserve;
    }

    pub fn usage(&self) -> IoUsage {
        self.usage
    }

    pub fn prefetch(
        &self,
        store: &impl BlockStore,
        blocks: &[BlockRef],
        kind: BlockKind,
        stage: usize,
    ) -> io::Result<()> {
        let mut reservation = self.clone();
        let mut seen = BTreeSet::new();
        let mut admitted = Vec::new();
        for &block in blocks {
            if store.readable(block)
                && seen.insert(block)
                && reservation.charge(
                    block,
                    kind,
                    stage,
                    store.is_cached(block),
                    store.is_remote(),
                )?
            {
                admitted.push(block);
            }
        }
        store.prefetch(&admitted);
        Ok(())
    }

    pub fn read<T: DeserializeOwned>(
        &mut self,
        store: &impl BlockStore,
        block: BlockRef,
        kind: BlockKind,
        stage: usize,
    ) -> io::Result<Option<T>> {
        self.read_bytes(store, block, kind, stage)?
            .map(|raw| serde_json::from_slice(&raw).map_err(io::Error::other))
            .transpose()
    }

    pub fn read_bytes(
        &mut self,
        store: &impl BlockStore,
        block: BlockRef,
        kind: BlockKind,
        stage: usize,
    ) -> io::Result<Option<Rc<[u8]>>> {
        if !store.readable(block) {
            return Ok(None);
        }
        let cached = store.is_cached(block);
        if !self.charge(block, kind, stage, cached, store.is_remote())? {
            return Ok(None);
        }
        let expanded = if let Some(bytes) = store.expanded(block) {
            bytes
        } else {
            let bytes = match store.cached(block) {
                Some(bytes) => bytes,
                None => store.fetch(block)?,
            };
            let expanded: Rc<[u8]> = crate::expand(block, &bytes)?.into();
            store.remember_expanded(block, expanded.clone());
            expanded
        };
        Ok(Some(expanded))
    }

    fn charge(
        &mut self,
        block: BlockRef,
        kind: BlockKind,
        stage: usize,
        cached: bool,
        remote: bool,
    ) -> io::Result<bool> {
        use crate::{
            DOCUMENT_EXPANDED_LIMIT, DOCUMENT_TRANSFER_LIMIT, POSTING_EXPANDED_LIMIT,
            SHORT_BLOCK_LIMIT,
        };
        let compressed = block.compressed as usize;
        let expanded = block.expanded as usize;
        let document = kind == BlockKind::Document;
        if block.compressed == 0
            || expanded > crate::MAX_EXPANDED_BLOCK
            || (document
                && (compressed > DOCUMENT_TRANSFER_LIMIT || expanded > DOCUMENT_EXPANDED_LIMIT))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid OGX block length",
            ));
        }

        if stage > self.stages || (document && self.document_slots == 0) {
            return Ok(false);
        }
        let reserved = self.document_slots - usize::from(document);
        let physical = usize::from(!cached);
        let transferred = physical * compressed;
        let posting = usize::from(self.posting_reserved);
        let reserved_transfer = reserved * DOCUMENT_TRANSFER_LIMIT + posting * SHORT_BLOCK_LIMIT;
        let reserved_expanded =
            reserved * DOCUMENT_EXPANDED_LIMIT + posting * POSTING_EXPANDED_LIMIT;
        if physical + reserved + posting > self.blocks.saturating_sub(self.usage.physical_reads)
            || transferred + reserved_transfer
                > self.transfer.saturating_sub(self.usage.transferred_bytes)
            || expanded + reserved_expanded
                > self.expanded.saturating_sub(self.usage.expanded_bytes)
        {
            return Ok(false);
        }
        self.document_slots = reserved;
        self.usage.stages = self.usage.stages.max(stage);
        self.usage.expanded_bytes += expanded;
        self.usage.transferred_bytes += transferred;
        if cached {
            self.usage.cache_hits += 1;
        } else {
            self.usage.physical_reads += 1;
            self.usage.remote_fetches += usize::from(remote);
            match kind {
                BlockKind::Directory => self.usage.directory_reads += 1,
                BlockKind::Index => self.usage.index_reads += 1,
                BlockKind::Document => self.usage.document_reads += 1,
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Store {
        reads: Cell<usize>,
        bytes: Vec<u8>,
        cached: bool,
    }

    impl BlockStore for Store {
        fn cached(&self, _: BlockRef) -> Option<Vec<u8>> {
            self.cached.then(|| self.bytes.clone())
        }

        fn fetch(&self, _: BlockRef) -> io::Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            Ok(self.bytes.clone())
        }

        fn is_remote(&self) -> bool {
            true
        }
    }

    #[test]
    fn reservation_protects_physical_reads_and_bytes() {
        let (bytes, expanded) = crate::encode(&42_u32).unwrap();
        let block = BlockRef {
            offset: 0,
            compressed: bytes.len() as u32,
            expanded,
        };
        let store = Store {
            reads: Cell::new(0),
            bytes,
            cached: false,
        };
        let mut budget = IoBudget::new(2, 32 * 1024, 64 * 1024, 2);
        assert!(budget.reserve_documents(1));
        assert_eq!(
            budget
                .read::<u32>(&store, block, BlockKind::Directory, 1)
                .unwrap(),
            Some(42)
        );
        assert_eq!(
            budget
                .read::<u32>(&store, block, BlockKind::Index, 2)
                .unwrap(),
            None
        );
        assert_eq!(
            budget
                .read::<u32>(&store, block, BlockKind::Document, 2)
                .unwrap(),
            Some(42)
        );
        assert_eq!(store.reads.get(), 2);
        assert_eq!(budget.usage().remote_fetches, 2);
        assert_eq!(budget.usage().document_reads, 1);
    }

    #[test]
    fn cached_blocks_still_charge_expansion() {
        let (bytes, expanded) = crate::encode(&42_u32).unwrap();
        let block = BlockRef {
            offset: 0,
            compressed: bytes.len() as u32,
            expanded,
        };
        let store = Store {
            reads: Cell::new(0),
            bytes,
            cached: true,
        };
        let mut budget = IoBudget::new(0, 0, expanded as usize, 1);
        assert_eq!(
            budget
                .read::<u32>(&store, block, BlockKind::Index, 1)
                .unwrap(),
            Some(42)
        );
        assert_eq!(
            budget
                .read::<u32>(&store, block, BlockKind::Index, 1)
                .unwrap(),
            None
        );
        let usage = budget.usage();
        assert_eq!(usage.physical_reads, 0);
        assert_eq!(usage.cache_hits, 1);
        assert_eq!(usage.expanded_bytes, expanded as usize);
    }
}
