use crate::Manifest;
use geo_core::{BlockRef, BlockStore, ChunkDirectory, IoUsage};
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub(crate) const FORMAT_VERSION: u32 = 3;
use geo_core::{HEADER_LEN as HEADER, Header};
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub struct FileStore {
    file: Mutex<File>,
    len: u64,
}

impl FileStore {
    fn check_range(&self, block: BlockRef) -> io::Result<()> {
        if block.offset < HEADER
            || block.compressed == 0
            || block
                .offset
                .checked_add(u64::from(block.compressed))
                .is_none_or(|end| end > self.len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "OGX block lies outside archive",
            ));
        }
        Ok(())
    }
}

impl BlockStore for FileStore {
    fn fetch(&self, block: BlockRef) -> io::Result<Vec<u8>> {
        self.check_range(block)?;
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("OGX file lock poisoned"))?;
        file.seek(SeekFrom::Start(block.offset))?;
        let mut bytes = vec![0; block.compressed as usize];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

pub(crate) struct Writer {
    file: BufWriter<File>,
    pub(crate) offset: u64,
    pub(crate) expanded_bytes: u64,
}

impl Writer {
    pub(crate) fn block<T: Serialize>(
        &mut self,
        value: &T,
        transfer_limit: usize,
        expanded_limit: usize,
    ) -> io::Result<BlockRef> {
        let (bytes, expanded) = geo_core::encode(value)?;
        self.write_block(&bytes, expanded, transfer_limit, expanded_limit)
    }

    pub(crate) fn bytes(&mut self, raw: &[u8], limit: usize) -> io::Result<BlockRef> {
        let (bytes, expanded) = geo_core::encode_bytes(raw)?;
        self.write_block(&bytes, expanded, limit, limit)
    }

    pub(crate) fn sorted_blocks<T: Serialize>(
        &mut self,
        rows: &[(String, T)],
        limit: usize,
    ) -> io::Result<ChunkDirectory> {
        let mut blocks = Vec::new();
        let mut start = 0;
        let mut size = 2; // JSON array brackets
        for (index, row) in rows.iter().enumerate() {
            let row_size = serde_json::to_vec(row).map_err(io::Error::other)?.len();
            if index > start && size + 1 + row_size > limit {
                self.write_sorted_chunk(&rows[start..index], limit, &mut blocks)?;
                start = index;
                size = 2;
            }
            size += row_size + usize::from(index > start);
        }
        if start < rows.len() {
            self.write_sorted_chunk(&rows[start..], limit, &mut blocks)?;
        }
        Ok(ChunkDirectory(blocks))
    }

    fn write_sorted_chunk<T: Serialize>(
        &mut self,
        rows: &[(String, T)],
        limit: usize,
        blocks: &mut Vec<(String, BlockRef)>,
    ) -> io::Result<()> {
        let (bytes, expanded) = geo_core::encode(&rows)?;
        if bytes.len() > limit && rows.len() > 1 {
            let (left, right) = rows.split_at(rows.len() / 2);
            self.write_sorted_chunk(left, limit, blocks)?;
            return self.write_sorted_chunk(right, limit, blocks);
        }
        let block = self.write_block(&bytes, expanded, limit, limit)?;
        blocks.push((rows[0].0.clone(), block));
        Ok(())
    }

    fn write_block(
        &mut self,
        bytes: &[u8],
        expanded: u32,
        transfer_limit: usize,
        expanded_limit: usize,
    ) -> io::Result<BlockRef> {
        if bytes.len() > transfer_limit || expanded as usize > expanded_limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "OGX block exceeds size limit: {} compressed / {expanded} expanded",
                    bytes.len()
                ),
            ));
        }
        let block = BlockRef {
            offset: self.offset,
            compressed: bytes.len() as u32,
            expanded,
        };
        self.file.write_all(bytes)?;
        self.expanded_bytes += u64::from(expanded);
        self.offset = self
            .offset
            .checked_add(u64::from(block.compressed))
            .ok_or_else(|| io::Error::other("OGX archive exceeds 64-bit offsets"))?;
        Ok(block)
    }
}

pub(crate) fn write(
    path: &Path,
    build: impl FnOnce(&mut Writer) -> io::Result<Manifest>,
) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid OGX output path"))?;
    let mut temporary = name.to_owned();
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = path.with_file_name(temporary);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        let mut writer = Writer {
            file: BufWriter::new(file),
            offset: HEADER,
            expanded_bytes: 0,
        };
        writer.file.write_all(&[0; HEADER as usize])?;
        let manifest = build(&mut writer)?;
        let block = writer.block(
            &manifest,
            geo_core::MAX_EXPANDED_BLOCK,
            geo_core::MAX_EXPANDED_BLOCK,
        )?;
        writer.file.seek(SeekFrom::Start(0))?;
        writer.file.write_all(b"OGX\0")?;
        writer
            .file
            .write_all(&manifest.format_version.to_le_bytes())?;
        writer.file.write_all(&block.offset.to_le_bytes())?;
        writer.file.write_all(&block.compressed.to_le_bytes())?;
        writer.file.write_all(&block.expanded.to_le_bytes())?;
        writer.file.flush()?;
        writer.file.get_ref().sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub(crate) fn open(path: &Path) -> io::Result<(FileStore, Manifest, IoUsage)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut header = [0_u8; HEADER as usize];
    file.read_exact(&mut header)?;
    let header = Header::parse(&header)?;
    let manifest = header.manifest;
    let store = FileStore {
        file: Mutex::new(file),
        len,
    };
    store.check_range(manifest)?;
    let (manifest, mut open_io): (Manifest, _) = header.read_manifest(&store)?;
    manifest.validate(header, len)?;
    open_io.physical_reads += 1;
    open_io.directory_reads += 1;
    open_io.transferred_bytes += HEADER as usize;
    open_io.stages += 1;
    Ok((store, manifest, open_io))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ogx, Profile, Section, SectionKind, tests::TempArchive};
    use overture_schema::Attribution;

    #[test]
    fn native_store_reads_index_blocks_beyond_four_gib() {
        let path = TempArchive::new();
        let offset = u64::from(u32::MAX) + 128;
        write(&path.0, |writer| {
            writer.file.seek(SeekFrom::Start(offset))?;
            writer.offset = offset;
            let index =
                crate::index::write_index(writer, Vec::new(), Default::default(), 128 * 1024)?;
            Ok(Manifest {
                format_version: 2,
                country_filter: None,
                normalizer_version: None,
                taxonomy_version: None,
                profile: Profile::Unified,
                release_id: "large-sparse-file".to_owned(),
                perspective_country: None,
                sections: vec![Section {
                    kind: SectionKind::Unified,
                    attribution: Attribution::collect("large-sparse-file", []),
                    index,
                    offsets: [offset, writer.offset],
                    selected_areas: Vec::new(),
                }],
            })
        })
        .unwrap();
        let archive = Ogx::open(&path.0).unwrap();
        assert!(archive.manifest.sections[0].index.search.offset > u64::from(u32::MAX));
        let answer = archive.search("unknown").unwrap();
        assert!(answer.hits.is_empty());
        assert_eq!(answer.meta.io.directory_reads, 1);
    }

    #[test]
    fn v3_sparse_archive_reads_above_four_gib_and_rejects_bad_page() {
        use crate::stream::Workspace;
        for invalid_page in [false, true] {
            let path = TempArchive::new();
            let offset = 1_u64 << 32;
            write(&path.0, |writer| {
                writer.file.seek(SeekFrom::Start(offset))?;
                writer.offset = offset;
                let workspace = Workspace::new(&path.0)?;
                let mut index = crate::index::V3IndexWriter::new(&workspace).finish(writer)?;
                if invalid_page {
                    let roots = index.v3.as_mut().unwrap();
                    let broken = writer.bytes(b"[[\"1/ff\",null]]", geo_core::PAGE_LIMIT)?;
                    roots.names.root = broken;
                }
                Ok(Manifest {
                    format_version: 3,
                    profile: Profile::Unified,
                    release_id: "sparse".into(),
                    perspective_country: None,
                    country_filter: None,
                    normalizer_version: Some(1),
                    taxonomy_version: Some("sparse".into()),
                    sections: vec![Section {
                        kind: SectionKind::Unified,
                        attribution: Attribution::collect("sparse", []),
                        index,
                        offsets: [offset, writer.offset],
                        selected_areas: Vec::new(),
                    }],
                })
            })
            .unwrap();
            let archive = Ogx::open(&path.0).unwrap();
            let root = archive.manifest.sections[0]
                .index
                .v3
                .as_ref()
                .unwrap()
                .names
                .root;
            assert!(root.offset > u64::from(u32::MAX));
            let result = archive.search("unknown");
            if invalid_page {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            } else {
                assert!(result.unwrap().hits.is_empty());
            }
        }
    }
}
