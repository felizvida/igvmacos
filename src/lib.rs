use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr, CString};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::sync::Mutex;

static ALIGNMENT_PREVIEW_JSON: Mutex<Option<CString>> = Mutex::new(None);
static VARIANT_PREVIEW_JSON: Mutex<Option<CString>> = Mutex::new(None);

#[derive(Clone, Debug)]
struct Interval {
    contig: String,
    start: u64,
    end: u64,
}

#[derive(Clone, Debug)]
struct PreviewRead {
    start: u64,
    end: u64,
    split: bool,
}

#[derive(Clone, Debug)]
struct PreviewJunction {
    start: u64,
    end: u64,
    count: u32,
}

#[derive(Clone, Debug)]
struct SamPreview {
    read_count: u32,
    split_read_count: u32,
    max_coverage: u32,
    coverage_bins: Vec<u32>,
    reads: Vec<PreviewRead>,
    junctions: Vec<PreviewJunction>,
}

#[derive(Clone, Debug)]
struct PreviewSampleCall {
    sample: String,
    genotype: String,
}

#[derive(Clone, Debug)]
struct VariantSitePreview {
    pos: u64,
    end: u64,
    id: String,
    reference: String,
    alternate: String,
    quality: Option<f64>,
    filter: String,
    called_samples: u32,
    alternate_samples: u32,
    sample_calls: Vec<PreviewSampleCall>,
}

#[derive(Clone, Debug)]
struct VcfPreview {
    site_count: u32,
    sample_count: u32,
    max_quality: f64,
    sites: Vec<VariantSitePreview>,
}

#[derive(Clone, Debug)]
enum VariantSourceKind {
    PlainVcf,
    GzipVcf,
}

#[derive(Clone, Debug)]
struct LocalVariantSource {
    path: String,
    kind: VariantSourceKind,
}

#[derive(Clone, Debug)]
enum AlignmentSourceKind {
    Sam,
    Bam,
}

#[derive(Clone, Debug)]
struct LocalAlignmentSource {
    path: String,
    kind: AlignmentSourceKind,
}

#[repr(C)]
struct ZStream {
    next_in: *mut u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *mut c_char,
    state: *mut c_void,
    zalloc: Option<unsafe extern "C" fn(*mut c_void, c_uint, c_uint) -> *mut c_void>,
    zfree: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_NO_FLUSH: c_int = 0;
#[cfg(test)]
const Z_FINISH: c_int = 4;
const MAX_WBITS: c_int = 15;
#[cfg(test)]
const Z_DEFAULT_COMPRESSION: c_int = -1;
#[cfg(test)]
const Z_DEFLATED: c_int = 8;
#[cfg(test)]
const Z_DEFAULT_STRATEGY: c_int = 0;

#[link(name = "z")]
unsafe extern "C" {
    fn zlibVersion() -> *const c_char;
    fn inflateInit2_(
        stream: *mut ZStream,
        window_bits: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn inflate(stream: *mut ZStream, flush: c_int) -> c_int;
    fn inflateEnd(stream: *mut ZStream) -> c_int;
    #[cfg(test)]
    fn deflateInit2_(
        stream: *mut ZStream,
        level: c_int,
        method: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn deflate(stream: *mut ZStream, flush: c_int) -> c_int;
    #[cfg(test)]
    fn deflateEnd(stream: *mut ZStream) -> c_int;
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 8);
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn parse_locus_interval(locus: &str) -> Option<Interval> {
    let trimmed = locus.trim();
    let (contig, coordinates) = trimmed.split_once(':')?;
    let (start_text, end_text) = coordinates.split_once('-').unwrap_or((coordinates, coordinates));
    let start = start_text.replace(',', "").parse::<u64>().ok()?;
    let end = end_text.replace(',', "").parse::<u64>().ok()?;
    let (start, end) = if end < start { (end, start) } else { (start, end) };
    Some(Interval {
        contig: contig.trim().to_string(),
        start,
        end,
    })
}

fn strip_chr_prefix(value: &str) -> &str {
    value.strip_prefix("chr")
        .or_else(|| value.strip_prefix("CHR"))
        .unwrap_or(value)
}

fn contigs_match(lhs: &str, rhs: &str) -> bool {
    lhs == rhs || strip_chr_prefix(lhs) == strip_chr_prefix(rhs)
}

fn ranges_overlap(lhs_start: u64, lhs_end: u64, rhs_start: u64, rhs_end: u64) -> bool {
    lhs_start <= rhs_end && rhs_start <= lhs_end
}

fn parse_info_end(info: &str) -> Option<u64> {
    for field in info.split(';') {
        let (key, value) = field.split_once('=')?;
        if key == "END" {
            return value.parse::<u64>().ok();
        }
    }
    None
}

fn parse_vcf_end(pos: u64, reference: &str, info: &str) -> u64 {
    parse_info_end(info)
        .unwrap_or_else(|| pos.saturating_add(reference.len().saturating_sub(1) as u64))
}

#[derive(Clone, Debug)]
struct TabixChunk {
    start: u64,
    end: u64,
}

#[derive(Clone, Debug)]
struct TabixReference {
    bins: HashMap<u32, Vec<TabixChunk>>,
}

#[derive(Clone, Debug)]
struct TabixIndex {
    sequence_names: Vec<String>,
    references: Vec<TabixReference>,
}

struct BgzfReader {
    file: File,
    file_len: u64,
    block_start: u64,
    next_block_start: u64,
    buffer: Vec<u8>,
    pos: usize,
    initialized: bool,
}

#[derive(Clone, Debug)]
struct BaiReference {
    bins: HashMap<u32, Vec<TabixChunk>>,
    linear_index: Vec<u64>,
}

#[derive(Clone, Debug)]
struct BaiIndex {
    references: Vec<BaiReference>,
}

#[derive(Clone, Debug)]
struct BamRecord {
    ref_id: i32,
    pos: u64,
    flag: u16,
    cigar_ops: Vec<u32>,
}

fn gzip_decompress_bytes(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let mut remaining = input;
    let mut output = Vec::with_capacity(input.len().saturating_mul(3).max(8192));
    let version = unsafe { zlibVersion() };

    while !remaining.is_empty() {
        if remaining.len() > c_uint::MAX as usize {
            return Err("Compressed payload is too large to decompress.".to_string());
        }

        let mut stream = ZStream {
            next_in: remaining.as_ptr() as *mut u8,
            avail_in: remaining.len() as c_uint,
            total_in: 0,
            next_out: std::ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: std::ptr::null_mut(),
            state: std::ptr::null_mut(),
            zalloc: None,
            zfree: None,
            opaque: std::ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        };

        let init_status = unsafe {
            inflateInit2_(
                &mut stream,
                32 + MAX_WBITS,
                version,
                std::mem::size_of::<ZStream>() as c_int,
            )
        };
        if init_status != Z_OK {
            return Err(format!(
                "Could not initialize gzip decompression (status {}).",
                init_status
            ));
        }

        let result = loop {
            let chunk_start = output.len();
            output.resize(chunk_start + 32768, 0);
            stream.next_out = output[chunk_start..].as_mut_ptr();
            stream.avail_out = 32768;

            let status = unsafe { inflate(&mut stream, Z_NO_FLUSH) };
            let bytes_written = 32768usize.saturating_sub(stream.avail_out as usize);
            output.truncate(chunk_start + bytes_written);

            if status == Z_STREAM_END {
                break Ok(());
            }
            if status != Z_OK {
                let message = if stream.msg.is_null() {
                    format!("gzip decompression failed with status {}.", status)
                } else {
                    format!(
                        "gzip decompression failed with status {}: {}",
                        status,
                        unsafe { CStr::from_ptr(stream.msg).to_string_lossy() }
                    )
                };
                break Err(message);
            }
        };

        let consumed = stream.total_in as usize;
        unsafe {
            inflateEnd(&mut stream);
        }
        result?;

        if consumed == 0 {
            break;
        }
        remaining = &remaining[consumed..];
    }

    Ok(output)
}

fn default_tabix_index_path(path: &str) -> String {
    format!("{}.tbi", path)
}

fn read_le_i32(bytes: &[u8], cursor: &mut usize) -> Result<i32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected end of Tabix index.".to_string());
    }
    let value = i32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(value)
}

fn read_le_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected end of Tabix index.".to_string());
    }
    let value = u32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(value)
}

fn read_le_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, String> {
    if *cursor + 8 > bytes.len() {
        return Err("Unexpected end of Tabix index.".to_string());
    }
    let value = u64::from_le_bytes(bytes[*cursor..*cursor + 8].try_into().unwrap());
    *cursor += 8;
    Ok(value)
}

fn parse_tabix_index(path: &str) -> Result<TabixIndex, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("Could not read Tabix index {}: {}", path, error))?;
    if bytes.len() < 4 || &bytes[0..4] != b"TBI\x01" {
        return Err(format!("Tabix index {} is not a valid .tbi file.", path));
    }

    let mut cursor = 4usize;
    let n_ref = read_le_i32(&bytes, &mut cursor)?;
    if n_ref < 0 {
        return Err(format!("Tabix index {} reported a negative reference count.", path));
    }

    let _format = read_le_i32(&bytes, &mut cursor)?;
    let _col_seq = read_le_i32(&bytes, &mut cursor)?;
    let _col_beg = read_le_i32(&bytes, &mut cursor)?;
    let _col_end = read_le_i32(&bytes, &mut cursor)?;
    let _meta = read_le_i32(&bytes, &mut cursor)?;
    let _skip = read_le_i32(&bytes, &mut cursor)?;
    let l_nm = read_le_i32(&bytes, &mut cursor)?;
    if l_nm < 0 {
        return Err(format!("Tabix index {} reported a negative sequence-name length.", path));
    }
    let name_length = l_nm as usize;
    if cursor + name_length > bytes.len() {
        return Err(format!("Tabix index {} ended before sequence names were complete.", path));
    }

    let names_bytes = &bytes[cursor..cursor + name_length];
    cursor += name_length;
    let sequence_names = names_bytes
        .split(|byte| *byte == 0)
        .filter(|value| !value.is_empty())
        .map(|value| String::from_utf8_lossy(value).to_string())
        .collect::<Vec<_>>();

    let mut references = Vec::with_capacity(n_ref as usize);
    for _ in 0..n_ref {
        let n_bin = read_le_i32(&bytes, &mut cursor)?;
        if n_bin < 0 {
            return Err(format!("Tabix index {} reported a negative bin count.", path));
        }

        let mut bins = HashMap::new();
        for _ in 0..n_bin {
            let bin = read_le_u32(&bytes, &mut cursor)?;
            let n_chunk = read_le_i32(&bytes, &mut cursor)?;
            if n_chunk < 0 {
                return Err(format!("Tabix index {} reported a negative chunk count.", path));
            }

            let mut chunks = Vec::with_capacity(n_chunk as usize);
            for _ in 0..n_chunk {
                chunks.push(TabixChunk {
                    start: read_le_u64(&bytes, &mut cursor)?,
                    end: read_le_u64(&bytes, &mut cursor)?,
                });
            }
            bins.insert(bin, chunks);
        }

        let n_intv = read_le_i32(&bytes, &mut cursor)?;
        if n_intv < 0 {
            return Err(format!("Tabix index {} reported a negative linear-index count.", path));
        }
        let skip_bytes = (n_intv as usize).saturating_mul(8);
        if cursor + skip_bytes > bytes.len() {
            return Err(format!("Tabix index {} ended before the linear index was complete.", path));
        }
        cursor += skip_bytes;

        references.push(TabixReference { bins });
    }

    Ok(TabixIndex {
        sequence_names,
        references,
    })
}

fn reg2bins(start_zero_based: u64, end_zero_based: u64) -> Vec<u32> {
    let mut bins = vec![0];
    if end_zero_based == 0 {
        return bins;
    }

    let end = end_zero_based.saturating_sub(1);
    bins.extend((1 + (start_zero_based >> 26)) as u32..=(1 + (end >> 26)) as u32);
    bins.extend((9 + (start_zero_based >> 23)) as u32..=(9 + (end >> 23)) as u32);
    bins.extend((73 + (start_zero_based >> 20)) as u32..=(73 + (end >> 20)) as u32);
    bins.extend((585 + (start_zero_based >> 17)) as u32..=(585 + (end >> 17)) as u32);
    bins.extend((4681 + (start_zero_based >> 14)) as u32..=(4681 + (end >> 14)) as u32);
    bins
}

fn merge_tabix_chunks(mut chunks: Vec<TabixChunk>) -> Vec<TabixChunk> {
    if chunks.is_empty() {
        return chunks;
    }

    chunks.sort_by_key(|chunk| chunk.start);
    let mut merged = Vec::with_capacity(chunks.len());
    let mut current = chunks[0].clone();
    for chunk in chunks.into_iter().skip(1) {
        if chunk.start <= current.end {
            current.end = current.end.max(chunk.end);
            continue;
        }
        merged.push(current);
        current = chunk;
    }
    merged.push(current);
    merged
}

fn find_tabix_reference_index(index: &TabixIndex, contig: &str) -> Option<usize> {
    index
        .sequence_names
        .iter()
        .position(|name| name == contig)
        .or_else(|| {
            index.sequence_names
                .iter()
                .position(|name| contigs_match(name, contig))
        })
}

fn query_tabix_chunks(index: &TabixIndex, interval: &Interval) -> Vec<TabixChunk> {
    let reference_index = match find_tabix_reference_index(index, &interval.contig) {
        Some(index) => index,
        None => return Vec::new(),
    };
    let reference = match index.references.get(reference_index) {
        Some(value) => value,
        None => return Vec::new(),
    };

    let start_zero_based = interval.start.saturating_sub(1);
    let end_zero_based = interval.end;
    let mut chunks = Vec::new();
    for bin in reg2bins(start_zero_based, end_zero_based) {
        if let Some(values) = reference.bins.get(&bin) {
            chunks.extend(values.iter().cloned());
        }
    }

    merge_tabix_chunks(chunks)
}

#[cfg(test)]
fn reg2bin(start_zero_based: u64, end_zero_based_exclusive: u64) -> u32 {
    if end_zero_based_exclusive == 0 {
        return 0;
    }

    let end = end_zero_based_exclusive.saturating_sub(1);
    if (start_zero_based >> 14) == (end >> 14) {
        return 4681 + (start_zero_based >> 14) as u32;
    }
    if (start_zero_based >> 17) == (end >> 17) {
        return 585 + (start_zero_based >> 17) as u32;
    }
    if (start_zero_based >> 20) == (end >> 20) {
        return 73 + (start_zero_based >> 20) as u32;
    }
    if (start_zero_based >> 23) == (end >> 23) {
        return 9 + (start_zero_based >> 23) as u32;
    }
    if (start_zero_based >> 26) == (end >> 26) {
        return 1 + (start_zero_based >> 26) as u32;
    }
    0
}

impl BgzfReader {
    fn open(path: &str) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|error| format!("Could not open BGZF source {}: {}", path, error))?;
        let file_len = file
            .metadata()
            .map_err(|error| format!("Could not inspect BGZF source {}: {}", path, error))?
            .len();

        Ok(Self {
            file,
            file_len,
            block_start: 0,
            next_block_start: 0,
            buffer: Vec::new(),
            pos: 0,
            initialized: false,
        })
    }

    fn load_block_at(&mut self, offset: u64) -> Result<bool, String> {
        if offset >= self.file_len {
            self.buffer.clear();
            self.pos = 0;
            self.block_start = offset;
            self.next_block_start = offset;
            self.initialized = true;
            return Ok(false);
        }

        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|error| format!("Could not seek BGZF block at {}: {}", offset, error))?;

        let mut fixed = [0u8; 12];
        self.file
            .read_exact(&mut fixed)
            .map_err(|error| format!("Could not read BGZF header at {}: {}", offset, error))?;

        if fixed[0] != 31 || fixed[1] != 139 || fixed[2] != 8 || (fixed[3] & 0x04) == 0 {
            return Err("Compressed VCF is not BGZF-formatted, so Tabix random access is unavailable.".to_string());
        }

        let extra_length = u16::from_le_bytes([fixed[10], fixed[11]]) as usize;
        let mut extra = vec![0u8; extra_length];
        self.file
            .read_exact(&mut extra)
            .map_err(|error| format!("Could not read BGZF extra fields at {}: {}", offset, error))?;

        let mut cursor = 0usize;
        let mut block_size = None;
        while cursor + 4 <= extra.len() {
            let si1 = extra[cursor];
            let si2 = extra[cursor + 1];
            let field_length =
                u16::from_le_bytes([extra[cursor + 2], extra[cursor + 3]]) as usize;
            cursor += 4;
            if cursor + field_length > extra.len() {
                return Err("BGZF extra fields were truncated.".to_string());
            }
            if si1 == b'B' && si2 == b'C' && field_length == 2 {
                block_size = Some(
                    u16::from_le_bytes([extra[cursor], extra[cursor + 1]]) as usize + 1,
                );
            }
            cursor += field_length;
        }

        let total_block_size = match block_size {
            Some(value) if value >= 18 => value,
            _ => return Err("Compressed VCF is missing a valid BGZF block-size field.".to_string()),
        };

        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|error| format!("Could not rewind BGZF block at {}: {}", offset, error))?;
        let mut compressed = vec![0u8; total_block_size];
        self.file
            .read_exact(&mut compressed)
            .map_err(|error| format!("Could not read BGZF block at {}: {}", offset, error))?;

        self.buffer = gzip_decompress_bytes(&compressed)?;
        self.pos = 0;
        self.block_start = offset;
        self.next_block_start = offset.saturating_add(total_block_size as u64);
        self.initialized = true;
        Ok(true)
    }

    fn seek_virtual(&mut self, virtual_offset: u64) -> Result<(), String> {
        let compressed_offset = virtual_offset >> 16;
        let uncompressed_offset = (virtual_offset & 0xFFFF) as usize;
        if !self.load_block_at(compressed_offset)? {
            return Err("Virtual offset points beyond the end of the BGZF file.".to_string());
        }
        if uncompressed_offset > self.buffer.len() {
            return Err("Virtual offset points beyond the end of the BGZF block.".to_string());
        }
        self.pos = uncompressed_offset;
        Ok(())
    }

    fn current_virtual_offset(&self) -> u64 {
        (self.block_start << 16) | (self.pos as u64)
    }

    fn read_exact_bytes_or_none(&mut self, len: usize) -> Result<Option<Vec<u8>>, String> {
        if len == 0 {
            return Ok(Some(Vec::new()));
        }

        let mut output = vec![0u8; len];
        let mut filled = 0usize;

        while filled < len {
            if !self.initialized && !self.load_block_at(0)? {
                return if filled == 0 {
                    Ok(None)
                } else {
                    Err("Unexpected end of BGZF stream.".to_string())
                };
            }

            if self.pos >= self.buffer.len() {
                if !self.load_block_at(self.next_block_start)? {
                    return if filled == 0 {
                        Ok(None)
                    } else {
                        Err("Unexpected end of BGZF stream.".to_string())
                    };
                }
                continue;
            }

            let available = (self.buffer.len() - self.pos).min(len - filled);
            output[filled..filled + available]
                .copy_from_slice(&self.buffer[self.pos..self.pos + available]);
            self.pos += available;
            filled += available;
        }

        Ok(Some(output))
    }

    fn read_exact_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        self.read_exact_bytes_or_none(len)?
            .ok_or_else(|| "Unexpected end of BGZF stream.".to_string())
    }

    fn read_line(&mut self, output: &mut String) -> Result<usize, String> {
        output.clear();
        let mut bytes = Vec::new();

        loop {
            if !self.initialized && !self.load_block_at(0)? {
                return Ok(0);
            }

            if self.pos >= self.buffer.len() {
                if !self.load_block_at(self.next_block_start)? {
                    break;
                }
                if self.buffer.is_empty() {
                    continue;
                }
            }

            let slice = &self.buffer[self.pos..];
            if let Some(newline_index) = slice.iter().position(|byte| *byte == b'\n') {
                bytes.extend_from_slice(&slice[..=newline_index]);
                self.pos += newline_index + 1;
                break;
            }

            bytes.extend_from_slice(slice);
            self.pos = self.buffer.len();
        }

        if bytes.is_empty() {
            return Ok(0);
        }
        if bytes.ends_with(b"\n") {
            bytes.pop();
            if bytes.ends_with(b"\r") {
                bytes.pop();
            }
        }

        *output = String::from_utf8_lossy(&bytes).into_owned();
        Ok(bytes.len())
    }
}

fn read_bgzf_vcf_header_samples(path: &str) -> Result<Vec<String>, String> {
    let mut reader = BgzfReader::open(path)?;
    reader.seek_virtual(0)?;

    let mut line = String::new();
    loop {
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            return Ok(Vec::new());
        }
        if !line.starts_with("#CHROM\t") {
            continue;
        }

        let columns: Vec<&str> = line.split('\t').collect();
        return Ok(if columns.len() > 9 {
            columns[9..].iter().map(|value| value.to_string()).collect()
        } else {
            Vec::new()
        });
    }
}

fn summarize_vcf_record(
    line: &str,
    interval: &Interval,
    sample_names: &[String],
    seen_records: &mut HashSet<String>,
    site_count: &mut u32,
    max_quality: &mut f64,
    sites: &mut Vec<VariantSitePreview>,
) {
    if line.is_empty() || line.starts_with('#') {
        return;
    }

    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() < 8 || !contigs_match(fields[0], &interval.contig) {
        return;
    }

    let pos = match fields[1].parse::<u64>() {
        Ok(value) if value > 0 => value,
        _ => return,
    };
    let reference = fields[3];
    let end = parse_vcf_end(pos, reference, fields[7]);
    if !ranges_overlap(pos, end, interval.start, interval.end) {
        return;
    }

    let record_key = format!("{}|{}|{}|{}|{}", fields[0], fields[1], fields[2], fields[3], fields[4]);
    if !seen_records.insert(record_key) {
        return;
    }

    *site_count = site_count.saturating_add(1);

    let quality = if fields[5] == "." {
        None
    } else {
        fields[5].parse::<f64>().ok()
    };
    if let Some(value) = quality {
        if value.is_finite() {
            *max_quality = max_quality.max(value);
        }
    }

    let mut called_samples = 0u32;
    let mut alternate_samples = 0u32;
    let mut sample_calls = Vec::new();
    if fields.len() > 8 && !sample_names.is_empty() {
        let format_fields: Vec<&str> = fields[8].split(':').collect();
        let gt_index = format_fields.iter().position(|field| *field == "GT").unwrap_or(0);

        for (sample_name, sample_value) in sample_names.iter().zip(fields[9..].iter()) {
            let sample_parts: Vec<&str> = sample_value.split(':').collect();
            let genotype = sample_parts.get(gt_index).copied().unwrap_or(".");
            if genotype == "." || genotype == "./." || genotype == ".|." {
                continue;
            }

            called_samples = called_samples.saturating_add(1);
            if genotype_uses_alternate_allele(genotype) {
                alternate_samples = alternate_samples.saturating_add(1);
                if sample_calls.len() < 4 {
                    sample_calls.push(PreviewSampleCall {
                        sample: sample_name.clone(),
                        genotype: genotype.to_string(),
                    });
                }
            }
        }
    }

    if sites.len() < 18 {
        sites.push(VariantSitePreview {
            pos,
            end,
            id: if fields[2] == "." {
                String::new()
            } else {
                fields[2].to_string()
            },
            reference: reference.to_string(),
            alternate: fields[4].to_string(),
            quality,
            filter: fields[6].to_string(),
            called_samples,
            alternate_samples,
            sample_calls,
        });
    }
}

fn accumulate_alignment_preview(
    blocks: &[(u64, u64)],
    junctions: &[(u64, u64)],
    split: bool,
    interval: &Interval,
    coverage_diff: &mut [i32],
    read_count: &mut u32,
    split_read_count: &mut u32,
    preview_reads: &mut Vec<PreviewRead>,
    junction_counts: &mut HashMap<(u64, u64), u32>,
) {
    let read_start = blocks.first().map(|block| block.0).unwrap_or(0);
    let read_end = blocks.last().map(|block| block.1).unwrap_or(0);
    if read_end < read_start || !ranges_overlap(read_start, read_end, interval.start, interval.end) {
        return;
    }

    *read_count = read_count.saturating_add(1);
    if split {
        *split_read_count = split_read_count.saturating_add(1);
    }

    if preview_reads.len() < 24 {
        preview_reads.push(PreviewRead {
            start: read_start,
            end: read_end,
            split,
        });
    }

    for &(block_start, block_end) in blocks {
        if !ranges_overlap(block_start, block_end, interval.start, interval.end) {
            continue;
        }

        let overlap_start = block_start.max(interval.start);
        let overlap_end = block_end.min(interval.end);
        let start_index = (overlap_start - interval.start) as usize;
        let end_index = (overlap_end - interval.start + 1) as usize;
        coverage_diff[start_index] += 1;
        if end_index < coverage_diff.len() {
            coverage_diff[end_index] -= 1;
        }
    }

    for &(junction_start, junction_end) in junctions {
        if ranges_overlap(junction_start, junction_end, interval.start, interval.end) {
            *junction_counts.entry((junction_start, junction_end)).or_insert(0) += 1;
        }
    }
}

fn finalize_alignment_preview(
    span: usize,
    coverage_diff: Vec<i32>,
    read_count: u32,
    split_read_count: u32,
    preview_reads: Vec<PreviewRead>,
    junction_counts: HashMap<(u64, u64), u32>,
) -> SamPreview {
    let mut coverage = Vec::with_capacity(span);
    let mut running = 0i32;
    let mut max_coverage = 0u32;
    for value in coverage_diff.into_iter().take(span) {
        running += value;
        let normalized = running.max(0) as u32;
        max_coverage = max_coverage.max(normalized);
        coverage.push(normalized);
    }

    let mut junctions: Vec<PreviewJunction> = junction_counts
        .into_iter()
        .map(|((start, end), count)| PreviewJunction { start, end, count })
        .collect();
    junctions.sort_by_key(|junction| (junction.start, junction.end));

    SamPreview {
        read_count,
        split_read_count,
        max_coverage,
        coverage_bins: build_coverage_bins(&coverage, 24),
        reads: preview_reads,
        junctions,
    }
}

fn resolve_local_variant_source(source: &str) -> Result<LocalVariantSource, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("Track source is empty.".to_string());
    }
    if trimmed.starts_with("file://") {
        return resolve_local_variant_source(trimmed.trim_start_matches("file://"));
    }
    if trimmed.contains("://") {
        return Err("Real variant previews are currently supported only for local VCF files.".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".vcf") {
        return Ok(LocalVariantSource {
            path: trimmed.to_string(),
            kind: VariantSourceKind::PlainVcf,
        });
    }
    if lower.ends_with(".vcf.gz") {
        return Ok(LocalVariantSource {
            path: trimmed.to_string(),
            kind: VariantSourceKind::GzipVcf,
        });
    }
    if lower.ends_with(".bcf") {
        return Err("Real variant previews are currently implemented for local VCF and VCF.gz files. BCF support is still pending.".to_string());
    }
    Err("Variant preview expects a local VCF, VCF.gz, or BCF source.".to_string())
}

fn genotype_uses_alternate_allele(genotype: &str) -> bool {
    genotype
        .split(['/', '|'])
        .any(|allele| !allele.is_empty() && allele != "." && allele != "0")
}

fn summarize_vcf_reader<R: BufRead>(reader: R, interval: &Interval) -> Result<VcfPreview, String> {
    let mut sample_names: Vec<String> = Vec::new();
    let mut sites = Vec::new();
    let mut site_count = 0u32;
    let mut max_quality = 0.0f64;
    let mut seen_records = HashSet::new();

    for line_result in reader.lines() {
        let line = line_result.map_err(|error| format!("Could not read VCF content: {}", error))?;
        if line.starts_with("##") {
            continue;
        }
        if line.starts_with("#CHROM\t") {
            let columns: Vec<&str> = line.split('\t').collect();
            if columns.len() > 9 {
                sample_names = columns[9..].iter().map(|value| value.to_string()).collect();
            }
            continue;
        }

        summarize_vcf_record(
            &line,
            interval,
            &sample_names,
            &mut seen_records,
            &mut site_count,
            &mut max_quality,
            &mut sites,
        );
    }

    Ok(VcfPreview {
        site_count,
        sample_count: sample_names.len() as u32,
        max_quality,
        sites,
    })
}

fn try_summarize_indexed_bgzip_vcf(
    source: &LocalVariantSource,
    interval: &Interval,
) -> Result<Option<VcfPreview>, String> {
    if !matches!(source.kind, VariantSourceKind::GzipVcf) {
        return Ok(None);
    }

    let index_path = default_tabix_index_path(&source.path);
    if !std::path::Path::new(&index_path).exists() {
        return Ok(None);
    }

    let index = parse_tabix_index(&index_path)?;
    let sample_names = read_bgzf_vcf_header_samples(&source.path)?;
    let chunks = query_tabix_chunks(&index, interval);
    if chunks.is_empty() {
        return Ok(Some(VcfPreview {
            site_count: 0,
            sample_count: sample_names.len() as u32,
            max_quality: 0.0,
            sites: Vec::new(),
        }));
    }

    let mut reader = BgzfReader::open(&source.path)?;
    let mut line = String::new();
    let mut sites = Vec::new();
    let mut site_count = 0u32;
    let mut max_quality = 0.0f64;
    let mut seen_records = HashSet::new();

    for chunk in chunks {
        reader.seek_virtual(chunk.start)?;
        loop {
            if reader.current_virtual_offset() >= chunk.end {
                break;
            }

            let bytes_read = reader.read_line(&mut line)?;
            if bytes_read == 0 {
                break;
            }

            summarize_vcf_record(
                &line,
                interval,
                &sample_names,
                &mut seen_records,
                &mut site_count,
                &mut max_quality,
                &mut sites,
            );
        }
    }

    Ok(Some(VcfPreview {
        site_count,
        sample_count: sample_names.len() as u32,
        max_quality,
        sites,
    }))
}

fn summarize_vcf_variants(source: &str, locus: &str) -> Result<VcfPreview, String> {
    let source = resolve_local_variant_source(source)?;
    let interval = parse_locus_interval(locus)
        .ok_or_else(|| "Variant preview requires a coordinate locus such as chr1:100-200.".to_string())?;

    if let Some(preview) = try_summarize_indexed_bgzip_vcf(&source, &interval)? {
        return Ok(preview);
    }

    match source.kind {
        VariantSourceKind::PlainVcf => {
            let file = File::open(&source.path)
                .map_err(|error| format!("Could not open variant source {}: {}", source.path, error))?;
            summarize_vcf_reader(BufReader::new(file), &interval)
        }
        VariantSourceKind::GzipVcf => {
            let bytes = fs::read(&source.path)
                .map_err(|error| format!("Could not read variant source {}: {}", source.path, error))?;
            let decompressed = gzip_decompress_bytes(&bytes)
                .map_err(|error| format!("Could not decompress variant source {}: {}", source.path, error))?;
            summarize_vcf_reader(BufReader::new(Cursor::new(decompressed)), &interval)
        }
    }
}

fn parse_cigar(cigar: &str, alignment_start: u64) -> Option<(Vec<(u64, u64)>, Vec<(u64, u64)>, bool)> {
    if cigar.is_empty() || cigar == "*" {
        return None;
    }

    let mut blocks = Vec::new();
    let mut junctions = Vec::new();
    let mut split = false;
    let mut digits = String::new();
    let mut ref_pos = alignment_start;

    for character in cigar.chars() {
        if character.is_ascii_digit() {
            digits.push(character);
            continue;
        }

        let length = digits.parse::<u64>().ok()?;
        digits.clear();

        match character {
            'M' | '=' | 'X' => {
                let block_start = ref_pos;
                ref_pos = ref_pos.saturating_add(length);
                let block_end = ref_pos.saturating_sub(1);
                if block_end >= block_start {
                    blocks.push((block_start, block_end));
                }
            }
            'D' => {
                ref_pos = ref_pos.saturating_add(length);
            }
            'N' => {
                split = true;
                let junction_start = ref_pos;
                ref_pos = ref_pos.saturating_add(length);
                let junction_end = ref_pos.saturating_sub(1);
                if junction_end >= junction_start {
                    junctions.push((junction_start, junction_end));
                }
            }
            'I' | 'S' | 'H' | 'P' => {}
            _ => return None,
        }
    }

    if !digits.is_empty() {
        return None;
    }

    if blocks.is_empty() {
        return None;
    }

    Some((blocks, junctions, split))
}

fn build_coverage_bins(coverage: &[u32], desired_bins: usize) -> Vec<u32> {
    if coverage.is_empty() {
        return vec![0];
    }

    let bin_count = desired_bins.max(1).min(coverage.len());
    let mut bins = Vec::with_capacity(bin_count);

    for bin_index in 0..bin_count {
        let start = bin_index * coverage.len() / bin_count;
        let mut end = (bin_index + 1) * coverage.len() / bin_count;
        if end <= start {
            end = (start + 1).min(coverage.len());
        }

        let mut max_value = 0;
        for value in &coverage[start..end] {
            max_value = max_value.max(*value);
        }
        bins.push(max_value);
    }

    bins
}

fn resolve_local_alignment_source(source: &str) -> Result<LocalAlignmentSource, String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err("Track source is empty.".to_string());
    }
    if trimmed.starts_with("file://") {
        return resolve_local_alignment_source(trimmed.trim_start_matches("file://"));
    }
    if trimmed.contains("://") {
        return Err("Real alignment previews are currently supported only for local SAM and BAM files.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".sam") {
        return Ok(LocalAlignmentSource {
            path: trimmed.to_string(),
            kind: AlignmentSourceKind::Sam,
        });
    }
    if lower.ends_with(".bam") {
        return Ok(LocalAlignmentSource {
            path: trimmed.to_string(),
            kind: AlignmentSourceKind::Bam,
        });
    }
    if lower.ends_with(".cram") {
        return Err(
            "Real alignment previews are currently implemented for local SAM and BAM files. CRAM support is still pending."
                .to_string(),
        );
    }
    Err("Alignment preview expects a local SAM, BAM, or CRAM source.".to_string())
}

fn summarize_sam_alignment(source: &str, locus: &str) -> Result<SamPreview, String> {
    let source = resolve_local_alignment_source(source)?;
    if !matches!(source.kind, AlignmentSourceKind::Sam) {
        return Err("Requested alignment source is not a SAM file.".to_string());
    }
    let interval = parse_locus_interval(locus)
        .ok_or_else(|| "Alignment preview requires a coordinate locus such as chr1:100-200.".to_string())?;

    let span = interval
        .end
        .checked_sub(interval.start)
        .and_then(|value| value.checked_add(1))
        .ok_or_else(|| "Requested locus span is too large to preview.".to_string())? as usize;

    let file = File::open(&source.path)
        .map_err(|error| format!("Could not open alignment source {}: {}", source.path, error))?;
    let reader = BufReader::new(file);

    let mut coverage_diff = vec![0i32; span + 1];
    let mut read_count = 0u32;
    let mut split_read_count = 0u32;
    let mut preview_reads = Vec::new();
    let mut junction_counts: HashMap<(u64, u64), u32> = HashMap::new();

    for line_result in reader.lines() {
        let line = line_result.map_err(|error| format!("Could not read {}: {}", source.path, error))?;
        if line.is_empty() || line.starts_with('@') {
            continue;
        }

        let mut fields = line.split('\t');
        let _qname = fields.next();
        let _flag = fields.next();
        let rname = match fields.next() {
            Some(value) => value,
            None => continue,
        };
        if !contigs_match(rname, &interval.contig) {
            continue;
        }

        let pos = match fields.next().and_then(|value| value.parse::<u64>().ok()) {
            Some(value) if value > 0 => value,
            _ => continue,
        };

        let _mapq = fields.next();
        let cigar = match fields.next() {
            Some(value) => value,
            None => continue,
        };

        let (blocks, junctions, split) = match parse_cigar(cigar, pos) {
            Some(value) => value,
            None => continue,
        };

        accumulate_alignment_preview(
            &blocks,
            &junctions,
            split,
            &interval,
            &mut coverage_diff,
            &mut read_count,
            &mut split_read_count,
            &mut preview_reads,
            &mut junction_counts,
        );
    }

    Ok(finalize_alignment_preview(
        span,
        coverage_diff,
        read_count,
        split_read_count,
        preview_reads,
        junction_counts,
    ))
}

fn default_bai_index_paths(path: &str) -> Vec<String> {
    let mut paths = vec![format!("{}.bai", path)];
    if let Some(stripped) = path.strip_suffix(".bam") {
        paths.push(format!("{}.bai", stripped));
    }
    paths.sort();
    paths.dedup();
    paths
}

fn parse_bai_index(path: &str) -> Result<BaiIndex, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("Could not read BAI index {}: {}", path, error))?;
    if bytes.len() < 4 || &bytes[0..4] != b"BAI\x01" {
        return Err(format!("BAI index {} is not a valid .bai file.", path));
    }

    let mut cursor = 4usize;
    let n_ref = read_le_i32(&bytes, &mut cursor)?;
    if n_ref < 0 {
        return Err(format!("BAI index {} reported a negative reference count.", path));
    }

    let mut references = Vec::with_capacity(n_ref as usize);
    for _ in 0..n_ref {
        let n_bin = read_le_i32(&bytes, &mut cursor)?;
        if n_bin < 0 {
            return Err(format!("BAI index {} reported a negative bin count.", path));
        }

        let mut bins = HashMap::new();
        for _ in 0..n_bin {
            let bin = read_le_u32(&bytes, &mut cursor)?;
            let n_chunk = read_le_i32(&bytes, &mut cursor)?;
            if n_chunk < 0 {
                return Err(format!("BAI index {} reported a negative chunk count.", path));
            }

            let mut chunks = Vec::with_capacity(n_chunk as usize);
            for _ in 0..n_chunk {
                chunks.push(TabixChunk {
                    start: read_le_u64(&bytes, &mut cursor)?,
                    end: read_le_u64(&bytes, &mut cursor)?,
                });
            }
            bins.insert(bin, chunks);
        }

        let n_intv = read_le_i32(&bytes, &mut cursor)?;
        if n_intv < 0 {
            return Err(format!("BAI index {} reported a negative linear-index count.", path));
        }
        let mut linear_index = Vec::with_capacity(n_intv as usize);
        for _ in 0..n_intv {
            linear_index.push(read_le_u64(&bytes, &mut cursor)?);
        }

        references.push(BaiReference { bins, linear_index });
    }

    Ok(BaiIndex { references })
}

fn query_bai_chunks(index: &BaiIndex, reference_index: usize, interval: &Interval) -> Vec<TabixChunk> {
    let reference = match index.references.get(reference_index) {
        Some(value) => value,
        None => return Vec::new(),
    };

    let start_zero_based = interval.start.saturating_sub(1);
    let end_zero_based = interval.end;
    let min_linear_offset = reference
        .linear_index
        .get((start_zero_based >> 14) as usize)
        .copied()
        .unwrap_or(0);

    let mut chunks = Vec::new();
    for bin in reg2bins(start_zero_based, end_zero_based) {
        if let Some(values) = reference.bins.get(&bin) {
            for chunk in values {
                if chunk.end > min_linear_offset {
                    chunks.push(chunk.clone());
                }
            }
        }
    }

    merge_tabix_chunks(chunks)
}

fn find_reference_index(reference_names: &[String], contig: &str) -> Option<usize> {
    reference_names
        .iter()
        .position(|name| name == contig)
        .or_else(|| reference_names.iter().position(|name| contigs_match(name, contig)))
}

fn parse_bam_cigar(cigar_ops: &[u32], alignment_start_1based: u64) -> Option<(Vec<(u64, u64)>, Vec<(u64, u64)>, bool)> {
    if cigar_ops.is_empty() {
        return None;
    }

    let mut blocks = Vec::new();
    let mut junctions = Vec::new();
    let mut split = false;
    let mut ref_pos = alignment_start_1based;

    for op in cigar_ops {
        let length = (*op >> 4) as u64;
        let code = (*op & 0xF) as u8;
        match code {
            0 | 7 | 8 => {
                let block_start = ref_pos;
                ref_pos = ref_pos.saturating_add(length);
                let block_end = ref_pos.saturating_sub(1);
                if block_end >= block_start {
                    blocks.push((block_start, block_end));
                }
            }
            2 => {
                ref_pos = ref_pos.saturating_add(length);
            }
            3 => {
                split = true;
                let junction_start = ref_pos;
                ref_pos = ref_pos.saturating_add(length);
                let junction_end = ref_pos.saturating_sub(1);
                if junction_end >= junction_start {
                    junctions.push((junction_start, junction_end));
                }
            }
            1 | 4 | 5 | 6 => {}
            _ => return None,
        }
    }

    if blocks.is_empty() {
        return None;
    }

    Some((blocks, junctions, split))
}

fn parse_bam_reference_names(reader: &mut BgzfReader) -> Result<Vec<String>, String> {
    reader.seek_virtual(0)?;
    let magic = reader.read_exact_bytes(4)?;
    if magic.as_slice() != b"BAM\x01" {
        return Err("Alignment source is not a valid BAM file.".to_string());
    }

    let header_length = i32::from_le_bytes(
        reader.read_exact_bytes(4)?[..4]
            .try_into()
            .map_err(|_| "Could not parse BAM header length.".to_string())?,
    );
    if header_length < 0 {
        return Err("BAM header reported a negative length.".to_string());
    }
    let header_length = header_length as usize;
    if header_length > 0 {
        let _ = reader.read_exact_bytes(header_length)?;
    }

    let reference_count = i32::from_le_bytes(
        reader.read_exact_bytes(4)?[..4]
            .try_into()
            .map_err(|_| "Could not parse BAM reference count.".to_string())?,
    );
    if reference_count < 0 {
        return Err("BAM header reported a negative reference count.".to_string());
    }

    let mut references = Vec::with_capacity(reference_count as usize);
    for _ in 0..reference_count {
        let name_length = i32::from_le_bytes(
            reader.read_exact_bytes(4)?[..4]
                .try_into()
                .map_err(|_| "Could not parse BAM reference-name length.".to_string())?,
        );
        if name_length <= 0 {
            return Err("BAM header reported an invalid reference-name length.".to_string());
        }
        let name_length = name_length as usize;
        let name_bytes = reader.read_exact_bytes(name_length)?;
        let name_end = name_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(name_bytes.len());
        let name = String::from_utf8_lossy(&name_bytes[..name_end]).to_string();
        let _reference_length = reader.read_exact_bytes(4)?;
        references.push(name);
    }

    Ok(references)
}

fn read_next_bam_record(reader: &mut BgzfReader) -> Result<Option<BamRecord>, String> {
    let block_size_bytes = match reader.read_exact_bytes_or_none(4)? {
        Some(value) => value,
        None => return Ok(None),
    };
    let block_size =
        i32::from_le_bytes(block_size_bytes[..4].try_into().unwrap());
    if block_size <= 0 {
        return Err("Encountered an invalid BAM record size.".to_string());
    }
    let payload = reader.read_exact_bytes(block_size as usize)?;
    if payload.len() < 32 {
        return Err("Encountered a truncated BAM record.".to_string());
    }

    let ref_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
    let pos = i32::from_le_bytes(payload[4..8].try_into().unwrap());
    let _bin_mq_nl = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    let flag_nc = u32::from_le_bytes(payload[12..16].try_into().unwrap());
    let l_read_name = (u32::from_le_bytes(payload[8..12].try_into().unwrap()) & 0xFF) as usize;
    let n_cigar_op = (flag_nc & 0xFFFF) as usize;
    let flag = (flag_nc >> 16) as u16;
    let l_seq = i32::from_le_bytes(payload[16..20].try_into().unwrap());

    if pos < 0 || l_seq < 0 {
        return Ok(Some(BamRecord {
            ref_id,
            pos: 0,
            flag,
            cigar_ops: Vec::new(),
        }));
    }

    let cigar_start = 32usize
        .checked_add(l_read_name)
        .ok_or_else(|| "BAM record overflowed while parsing read name.".to_string())?;
    let cigar_end = cigar_start
        .checked_add(n_cigar_op.saturating_mul(4))
        .ok_or_else(|| "BAM record overflowed while parsing CIGAR operations.".to_string())?;
    if cigar_end > payload.len() {
        return Err("Encountered a truncated BAM CIGAR payload.".to_string());
    }

    let mut cigar_ops = Vec::with_capacity(n_cigar_op);
    for chunk in payload[cigar_start..cigar_end].chunks_exact(4) {
        cigar_ops.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }

    Ok(Some(BamRecord {
        ref_id,
        pos: pos as u64 + 1,
        flag,
        cigar_ops,
    }))
}

fn summarize_bam_alignment(source: &str, locus: &str) -> Result<SamPreview, String> {
    let source = resolve_local_alignment_source(source)?;
    if !matches!(source.kind, AlignmentSourceKind::Bam) {
        return Err("Requested alignment source is not a BAM file.".to_string());
    }
    let interval = parse_locus_interval(locus)
        .ok_or_else(|| "Alignment preview requires a coordinate locus such as chr1:100-200.".to_string())?;

    let span = interval
        .end
        .checked_sub(interval.start)
        .and_then(|value| value.checked_add(1))
        .ok_or_else(|| "Requested locus span is too large to preview.".to_string())? as usize;

    let index_path = default_bai_index_paths(&source.path)
        .into_iter()
        .find(|candidate| std::path::Path::new(candidate).exists())
        .ok_or_else(|| format!("Could not find a BAI index for {}.", source.path))?;
    let index = parse_bai_index(&index_path)?;

    let mut reader = BgzfReader::open(&source.path)?;
    let reference_names = parse_bam_reference_names(&mut reader)?;
    let reference_index = match find_reference_index(&reference_names, &interval.contig) {
        Some(value) => value,
        None => {
            return Ok(SamPreview {
                read_count: 0,
                split_read_count: 0,
                max_coverage: 0,
                coverage_bins: build_coverage_bins(&vec![0u32; span], 24),
                reads: Vec::new(),
                junctions: Vec::new(),
            })
        }
    };
    let chunks = query_bai_chunks(&index, reference_index, &interval);
    if chunks.is_empty() {
        return Ok(SamPreview {
            read_count: 0,
            split_read_count: 0,
            max_coverage: 0,
            coverage_bins: build_coverage_bins(&vec![0u32; span], 24),
            reads: Vec::new(),
            junctions: Vec::new(),
        });
    }

    let mut coverage_diff = vec![0i32; span + 1];
    let mut read_count = 0u32;
    let mut split_read_count = 0u32;
    let mut preview_reads = Vec::new();
    let mut junction_counts: HashMap<(u64, u64), u32> = HashMap::new();
    let mut seen_offsets = HashSet::new();

    for chunk in chunks {
        reader.seek_virtual(chunk.start)?;
        loop {
            let record_offset = reader.current_virtual_offset();
            if record_offset >= chunk.end {
                break;
            }

            let record = match read_next_bam_record(&mut reader)? {
                Some(value) => value,
                None => break,
            };
            if !seen_offsets.insert(record_offset) {
                continue;
            }
            if record.flag & 0x4 != 0 || record.ref_id != reference_index as i32 || record.cigar_ops.is_empty() {
                continue;
            }

            let (blocks, junctions, split) = match parse_bam_cigar(&record.cigar_ops, record.pos) {
                Some(value) => value,
                None => continue,
            };

            accumulate_alignment_preview(
                &blocks,
                &junctions,
                split,
                &interval,
                &mut coverage_diff,
                &mut read_count,
                &mut split_read_count,
                &mut preview_reads,
                &mut junction_counts,
            );
        }
    }

    Ok(finalize_alignment_preview(
        span,
        coverage_diff,
        read_count,
        split_read_count,
        preview_reads,
        junction_counts,
    ))
}

fn build_alignment_preview_json_string(source: &str, locus: &str) -> String {
    let preview_result = match resolve_local_alignment_source(source) {
        Ok(resolved) => match resolved.kind {
            AlignmentSourceKind::Sam => summarize_sam_alignment(source, locus),
            AlignmentSourceKind::Bam => summarize_bam_alignment(source, locus),
        },
        Err(message) => Err(message),
    };

    match preview_result {
        Ok(preview) => {
            let coverage_bins = preview
                .coverage_bins
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let reads = preview
                .reads
                .iter()
                .map(|read| {
                    format!(
                        "{{\"start\":{},\"end\":{},\"split\":{}}}",
                        read.start,
                        read.end,
                        if read.split { "true" } else { "false" }
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let junctions = preview
                .junctions
                .iter()
                .map(|junction| {
                    format!(
                        "{{\"start\":{},\"end\":{},\"count\":{}}}",
                        junction.start, junction.end, junction.count
                    )
                })
                .collect::<Vec<_>>()
                .join(",");

            format!(
                concat!(
                    "{{",
                    "\"ok\":true,",
                    "\"source\":\"{}\",",
                    "\"locus\":\"{}\",",
                    "\"message\":\"Loaded {} overlapping alignment read(s).\",",
                    "\"read_count\":{},",
                    "\"split_read_count\":{},",
                    "\"max_coverage\":{},",
                    "\"coverage_bins\":[{}],",
                    "\"reads\":[{}],",
                    "\"junctions\":[{}]",
                    "}}"
                ),
                json_escape(source),
                json_escape(locus),
                preview.read_count,
                preview.read_count,
                preview.split_read_count,
                preview.max_coverage,
                coverage_bins,
                reads,
                junctions
            )
        }
        Err(message) => format!(
            "{{\"ok\":false,\"source\":\"{}\",\"locus\":\"{}\",\"message\":\"{}\"}}",
            json_escape(source),
            json_escape(locus),
            json_escape(&message)
        ),
    }
}

fn build_variant_preview_json_string(source: &str, locus: &str) -> String {
    match summarize_vcf_variants(source, locus) {
        Ok(preview) => {
            let sites = preview
                .sites
                .iter()
                .map(|site| {
                    let sample_calls = site
                        .sample_calls
                        .iter()
                        .map(|call| {
                            format!(
                                "{{\"sample\":\"{}\",\"genotype\":\"{}\"}}",
                                json_escape(&call.sample),
                                json_escape(&call.genotype)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    let quality = site
                        .quality
                        .map(|value| format!("{:.2}", value))
                        .unwrap_or_else(|| "null".to_string());
                    format!(
                        concat!(
                            "{{",
                            "\"pos\":{},",
                            "\"end\":{},",
                            "\"id\":\"{}\",",
                            "\"ref\":\"{}\",",
                            "\"alt\":\"{}\",",
                            "\"qual\":{},",
                            "\"filter\":\"{}\",",
                            "\"called_samples\":{},",
                            "\"alternate_samples\":{},",
                            "\"sample_calls\":[{}]",
                            "}}"
                        ),
                        site.pos,
                        site.end,
                        json_escape(&site.id),
                        json_escape(&site.reference),
                        json_escape(&site.alternate),
                        quality,
                        json_escape(&site.filter),
                        site.called_samples,
                        site.alternate_samples,
                        sample_calls
                    )
                })
                .collect::<Vec<_>>()
                .join(",");

            format!(
                concat!(
                    "{{",
                    "\"ok\":true,",
                    "\"source\":\"{}\",",
                    "\"locus\":\"{}\",",
                    "\"message\":\"Loaded {} overlapping VCF site(s).\",",
                    "\"site_count\":{},",
                    "\"sample_count\":{},",
                    "\"max_quality\":{:.2},",
                    "\"sites\":[{}]",
                    "}}"
                ),
                json_escape(source),
                json_escape(locus),
                preview.site_count,
                preview.site_count,
                preview.sample_count,
                preview.max_quality,
                sites
            )
        }
        Err(message) => format!(
            "{{\"ok\":false,\"source\":\"{}\",\"locus\":\"{}\",\"message\":\"{}\"}}",
            json_escape(source),
            json_escape(locus),
            json_escape(&message)
        ),
    }
}

const FEATURE_INVENTORY_JSON: &str = concat!(
    r#"
{
  "features": [
    {
      "category": "Navigation",
      "name": "Whole-genome, chromosome, locus, gene, and mutation search",
      "phase": "MVP",
      "status": "scaffolded",
      "notes": "Support All, chr:start-end, gene symbols, mutation shortcuts such as KRAS:G12C, and multi-locus inputs."
    },
    {
      "category": "Reference",
      "name": "Reference genome switching and hosted genome metadata",
      "phase": "MVP",
      "status": "planned",
      "notes": "Load curated genomes first, then add local FASTA, 2bit, and GenBank ingest with index awareness."
    },
    {
      "category": "Tracks",
      "name": "Track loading from files, URLs, and hosted catalogs",
      "phase": "MVP",
      "status": "scaffolded",
      "notes": "Native shell already supports local files and URLs. Hosted catalogs and cloud auth are follow-on work."
    },
    {
      "category": "Sessions",
      "name": "Session persistence and reload",
      "phase": "MVP",
      "status": "scaffolded",
      "notes": "Prototype saves and opens a native JSON session schema. IGV XML import belongs in the next phase."
    },
    {
      "category": "Rendering",
      "name": "Track ordering, visibility windows, layout modes, and autoscale",
      "phase": "Phase 2",
      "status": "planned",
      "notes": "Replace the preview canvas with dedicated annotation, quantitative, and coverage renderers."
    },
    {
      "category": "Export",
      "name": "PNG and SVG snapshot export",
      "phase": "MVP",
      "status": "partially implemented",
      "notes": "PNG snapshot export is live in the prototype. SVG export should arrive with the richer scene graph."
    },
    {
      "category": "ROI",
      "name": "Regions of interest, region navigator, and gene-list workflows",
      "phase": "MVP",
      "status": "scaffolded",
      "notes": "Prototype supports ROI overlays. Region collections and gene-list tooling are next."
    },
    {
      "category": "Alignments",
      "name": "BAM, SAM, and CRAM review with coverage, pairing, coloring, sorting, and grouping",
      "phase": "Phase 3",
      "status": "planned",
      "notes": "Add read pileups, paired-end layout, base coloring, splice junctions, and downsampling controls."
    },
    {
      "category": "RNA-seq",
      "name": "Split-read and splice-junction visualization",
      "phase": "Phase 3",
      "status": "planned",
      "notes": "Native canvas should expose junction arcs, sashimi-like summaries, and RNA-specific alignment toggles."
    },
    {
      "category": "Variants",
      "name": "VCF-driven variant review and genotype-aware display",
      "phase": "Phase 3",
      "status": "planned",
      "notes": "Track engine should support variant density, site detail popovers, and review-centric filtering."
    },
    {
      "category": "Automation",
      "name": "Batch scripts, reproducible snapshots, and external control",
      "phase": "Phase 4",
      "status": "planned",
      "notes": "Expose a native command layer for scriptable navigation, loading, and snapshot generation."
    },
    {
      "category": "Preferences",
      "name": "Global preferences and per-track display controls",
      "phase": "Phase 2",
      "status": "planned",
      "notes": "Move Java preferences into a native settings layer backed by JSON and macOS defaults integration."
    }
  ]
}
"#,
    "\0"
);

const ROADMAP_JSON: &str = concat!(
    r#"
{
  "milestones": [
    {
      "phase": "MVP",
      "objective": "Native macOS workbench",
      "deliverables": "Menus, toolbar, file and URL track loading, session JSON, loci parsing, ROI overlays, and PNG snapshots."
    },
    {
      "phase": "Phase 2",
      "objective": "Genome and track rendering parity",
      "deliverables": "Reference sequence, annotation layout, quantitative plots, autoscale, visibility windows, and richer preferences."
    },
    {
      "phase": "Phase 3",
      "objective": "Deep review workflows",
      "deliverables": "Alignment pileups, paired-end review, splice junctions, coverage tracks, and VCF-centric variant review."
    },
    {
      "phase": "Phase 4",
      "objective": "Automation and ecosystem fit",
      "deliverables": "Batch commands, session importers, hosted-track catalogs, cloud authentication, and reproducible export pipelines."
    }
  ]
}
"#,
    "\0"
);

const DESIGN_NOTES_MARKDOWN: &str = concat!(
    r#"
# Native Rewrite Notes

- Qt Widgets provides the native macOS shell, menus, dialogs, docks, and rendering surface.
- Rust owns stable product concepts: genomes, loci, sessions, tracks, feature catalogs, and future back-end parsers.
- The current canvas is a deliberate stepping stone. It proves the interaction model while leaving room for high-performance renderers later.
- Keep sessions JSON-first in the native app, then add an importer for IGV XML sessions once the track model is stable.
- Treat alignment and variant review as separate engines with shared viewport, scale, and annotation services.
- Favor a tiled render pipeline so the same viewport can back whole-genome, quantitative, annotation, and read-level zoom states.
"#,
    "\0"
);

const SOURCE_LINKS_MARKDOWN: &str = concat!(
    r#"
# Official Sources

- [IGV Desktop: Loading and removing tracks](https://igv.org/doc/desktop/UserGuide/loading_data/)
- [IGV Desktop: Navigating the view](https://igv.org/doc/desktop/UserGuide/navigation/)
- [IGV Desktop: Saving images](https://igv.org/doc/desktop/UserGuide/saving_images/)
- [IGV Desktop: Data track file formats](https://igv.org/doc/desktop/FileFormats/DataTracks/)
- [IGV Desktop: Paired-end alignments](https://igv.org/doc/desktop/UserGuide/tracks/alignments/paired_end_alignments/index.html)
- [IGV Desktop: RNA-seq data](https://igv.org/doc/desktop/UserGuide/tracks/alignments/rna_seq/)
- [IGV snapshot build notes](https://igv.org/doc/desktop/DownloadSnapshot/)
"#,
    "\0"
);

const DEMO_SESSION_JSON: &str = concat!(
    r#"
{
  "schema": "igv-native-session/v1",
  "genome": "GRCh38/hg38",
  "locus": "chr17:43,044,294-43,125,482",
  "multi_locus": false,
  "loci": [
    "chr17:43,044,294-43,125,482"
  ],
  "rois": [
    {
      "locus": "chr17:43,070,000-43,075,000",
      "label": "BRCA1 ROI"
    }
  ],
  "tracks": [
    {
      "name": "Reference Sequence",
      "kind": "reference",
      "source": "builtin://reference",
      "visibility": "always"
    },
    {
      "name": "RefSeq Genes",
      "kind": "annotation",
      "source": "builtin://genes",
      "visibility": "always"
    },
    {
      "name": "Tumor DNA BAM",
      "kind": "alignment",
      "source": "demo://tumor.bam",
      "visibility": "zoomed"
    },
    {
      "name": "RNA Junctions",
      "kind": "splice",
      "source": "demo://rna.bam",
      "visibility": "zoomed"
    },
    {
      "name": "Somatic Variants",
      "kind": "variant",
      "source": "demo://variants.vcf.gz",
      "visibility": "zoomed"
    },
    {
      "name": "Copy Number",
      "kind": "quantitative",
      "source": "demo://copy-number.seg",
      "visibility": "chromosome"
    }
  ],
  "genomes": [
    "GRCh38/hg38",
    "T2T-CHM13v2",
    "GRCm39/mm39",
    "hg19"
  ]
}
"#,
    "\0"
);

#[no_mangle]
pub extern "C" fn igv_feature_inventory_json() -> *const c_char {
    FEATURE_INVENTORY_JSON.as_ptr().cast()
}

#[no_mangle]
pub extern "C" fn igv_roadmap_json() -> *const c_char {
    ROADMAP_JSON.as_ptr().cast()
}

#[no_mangle]
pub extern "C" fn igv_design_notes_markdown() -> *const c_char {
    DESIGN_NOTES_MARKDOWN.as_ptr().cast()
}

#[no_mangle]
pub extern "C" fn igv_source_links_markdown() -> *const c_char {
    SOURCE_LINKS_MARKDOWN.as_ptr().cast()
}

#[no_mangle]
pub extern "C" fn igv_demo_session_json() -> *const c_char {
    DEMO_SESSION_JSON.as_ptr().cast()
}

#[no_mangle]
pub extern "C" fn igv_alignment_preview_json(
    source: *const c_char,
    locus: *const c_char,
) -> *const c_char {
    let source = unsafe { source.as_ref() }
        .and_then(|_| unsafe { CStr::from_ptr(source).to_str().ok() })
        .unwrap_or_default();
    let locus = unsafe { locus.as_ref() }
        .and_then(|_| unsafe { CStr::from_ptr(locus).to_str().ok() })
        .unwrap_or_default();

    let response = build_alignment_preview_json_string(source, locus);
    let c_string = CString::new(response)
        .unwrap_or_else(|_| CString::new("{\"ok\":false,\"message\":\"Could not encode alignment preview.\"}").unwrap());

    let mut buffer = ALIGNMENT_PREVIEW_JSON.lock().unwrap();
    *buffer = Some(c_string);
    buffer
        .as_ref()
        .map(|value| value.as_ptr())
        .unwrap_or(std::ptr::null())
}

#[no_mangle]
pub extern "C" fn igv_variant_preview_json(
    source: *const c_char,
    locus: *const c_char,
) -> *const c_char {
    let source = unsafe { source.as_ref() }
        .and_then(|_| unsafe { CStr::from_ptr(source).to_str().ok() })
        .unwrap_or_default();
    let locus = unsafe { locus.as_ref() }
        .and_then(|_| unsafe { CStr::from_ptr(locus).to_str().ok() })
        .unwrap_or_default();

    let response = build_variant_preview_json_string(source, locus);
    let c_string = CString::new(response)
        .unwrap_or_else(|_| CString::new("{\"ok\":false,\"message\":\"Could not encode variant preview.\"}").unwrap());

    let mut buffer = VARIANT_PREVIEW_JSON.lock().unwrap();
    *buffer = Some(c_string);
    buffer
        .as_ref()
        .map(|value| value.as_ptr())
        .unwrap_or(std::ptr::null())
}

#[cfg(test)]
mod tests {
    use super::{
        build_alignment_preview_json_string, build_variant_preview_json_string, reg2bin,
        zlibVersion, ZStream, Z_DEFAULT_COMPRESSION, Z_DEFAULT_STRATEGY, Z_DEFLATED, Z_FINISH,
        Z_OK, MAX_WBITS, deflate, deflateEnd, deflateInit2_,
    };
    use std::env;
    use std::fs;
    use std::process;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_path(file_name: &str) -> std::path::PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::temp_dir().join(format!(
            "igv-native-core-{}-{}-{}",
            process::id(),
            timestamp,
            file_name
        ))
    }

    fn gzip_member_bytes(input: &[u8]) -> Vec<u8> {
        let mut stream = ZStream {
            next_in: input.as_ptr() as *mut u8,
            avail_in: input.len() as u32,
            total_in: 0,
            next_out: std::ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: std::ptr::null_mut(),
            state: std::ptr::null_mut(),
            zalloc: None,
            zfree: None,
            opaque: std::ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        };

        let version = unsafe { zlibVersion() };
        let init_status = unsafe {
            deflateInit2_(
                &mut stream,
                Z_DEFAULT_COMPRESSION,
                Z_DEFLATED,
                16 + MAX_WBITS,
                8,
                Z_DEFAULT_STRATEGY,
                version,
                std::mem::size_of::<ZStream>() as i32,
            )
        };
        assert_eq!(init_status, Z_OK);

        let mut output = vec![0u8; input.len().saturating_mul(2).max(256)];
        loop {
            if stream.total_out as usize >= output.len() {
                output.resize(output.len().saturating_mul(2).max(256), 0);
            }
            let write_offset = stream.total_out as usize;
            stream.next_out = output[write_offset..].as_mut_ptr();
            stream.avail_out = (output.len() - write_offset) as u32;

            let status = unsafe { deflate(&mut stream, Z_FINISH) };
            if status == super::Z_STREAM_END {
                break;
            }
            assert_eq!(status, Z_OK);
        }

        unsafe {
            deflateEnd(&mut stream);
        }

        output.truncate(stream.total_out as usize);
        output
    }

    fn gzip_fixture(input_path: &std::path::Path, output_path: &std::path::Path) {
        let input = fs::read(input_path).unwrap();
        fs::write(output_path, gzip_member_bytes(&input)).unwrap();
    }

    fn bgzf_block_bytes(input: &[u8]) -> Vec<u8> {
        let gzip = gzip_member_bytes(input);
        assert!(gzip.len() > 18);

        let payload = &gzip[10..gzip.len() - 8];
        let trailer = &gzip[gzip.len() - 8..];
        let total_size = 18 + payload.len() + trailer.len();
        assert!(total_size <= 65536);

        let mut bgzf = vec![
            31, 139, 8, 4, 0, 0, 0, 0, 0, 255, 6, 0, b'B', b'C', 2, 0, 0, 0,
        ];
        let bsize = (total_size - 1) as u16;
        bgzf[16..18].copy_from_slice(&bsize.to_le_bytes());
        bgzf.extend_from_slice(payload);
        bgzf.extend_from_slice(trailer);
        bgzf
    }

    fn write_simple_tabix_index(
        output_path: &std::path::Path,
        reference_name: &str,
        chunk_start: u64,
        chunk_end: u64,
    ) {
        fn push_i32(bytes: &mut Vec<u8>, value: i32) {
            bytes.extend_from_slice(&value.to_le_bytes());
        }

        fn push_u32(bytes: &mut Vec<u8>, value: u32) {
            bytes.extend_from_slice(&value.to_le_bytes());
        }

        fn push_u64(bytes: &mut Vec<u8>, value: u64) {
            bytes.extend_from_slice(&value.to_le_bytes());
        }

        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"TBI\x01");
        push_i32(&mut bytes, 1);
        push_i32(&mut bytes, 2);
        push_i32(&mut bytes, 1);
        push_i32(&mut bytes, 2);
        push_i32(&mut bytes, 0);
        push_i32(&mut bytes, '#' as i32);
        push_i32(&mut bytes, 0);

        let names = format!("{}\0", reference_name);
        push_i32(&mut bytes, names.len() as i32);
        bytes.extend_from_slice(names.as_bytes());

        push_i32(&mut bytes, 1);
        push_u32(&mut bytes, 0);
        push_i32(&mut bytes, 1);
        push_u64(&mut bytes, chunk_start);
        push_u64(&mut bytes, chunk_end);
        push_i32(&mut bytes, 0);

        fs::write(output_path, bytes).unwrap();
    }

    fn push_i32(bytes: &mut Vec<u8>, value: i32) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn push_u32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn reference_span_from_cigar(cigar_ops: &[u32]) -> u64 {
        cigar_ops.iter().fold(0u64, |span, op| {
            let length = (op >> 4) as u64;
            match op & 0xF {
                0 | 2 | 3 | 7 | 8 => span + length,
                _ => span,
            }
        })
    }

    fn bam_record_bytes(qname: &str, ref_id: i32, pos_zero_based: i32, cigar_ops: &[u32], sequence_len: usize) -> Vec<u8> {
        let read_name = format!("{}\0", qname);
        let l_read_name = read_name.len() as u8;
        let n_cigar_op = cigar_ops.len() as u16;
        let flag = 0u16;
        let end_exclusive = pos_zero_based as u64 + reference_span_from_cigar(cigar_ops);
        let bin = reg2bin(pos_zero_based as u64, end_exclusive) as u32;
        let bin_mq_nl = (bin << 16) | ((60u32) << 8) | l_read_name as u32;
        let flag_nc = ((flag as u32) << 16) | n_cigar_op as u32;
        let l_seq = sequence_len as i32;
        let seq_bytes = vec![0u8; sequence_len.div_ceil(2)];
        let qual_bytes = vec![30u8; sequence_len];

        let block_size = 32
            + read_name.len()
            + cigar_ops.len() * 4
            + seq_bytes.len()
            + qual_bytes.len();

        let mut bytes = Vec::with_capacity(4 + block_size);
        push_i32(&mut bytes, block_size as i32);
        push_i32(&mut bytes, ref_id);
        push_i32(&mut bytes, pos_zero_based);
        push_u32(&mut bytes, bin_mq_nl);
        push_u32(&mut bytes, flag_nc);
        push_i32(&mut bytes, l_seq);
        push_i32(&mut bytes, -1);
        push_i32(&mut bytes, -1);
        push_i32(&mut bytes, 0);
        bytes.extend_from_slice(read_name.as_bytes());
        for op in cigar_ops {
            push_u32(&mut bytes, *op);
        }
        bytes.extend_from_slice(&seq_bytes);
        bytes.extend_from_slice(&qual_bytes);
        bytes
    }

    fn write_simple_bam_with_bai(
        bam_path: &std::path::Path,
        bai_path: &std::path::Path,
        reference_name: &str,
        records: Vec<Vec<u8>>,
    ) {
        let mut bam_plain = Vec::new();
        bam_plain.extend_from_slice(b"BAM\x01");
        push_i32(&mut bam_plain, 0);
        push_i32(&mut bam_plain, 1);
        let reference_name_nul = format!("{}\0", reference_name);
        push_i32(&mut bam_plain, reference_name_nul.len() as i32);
        bam_plain.extend_from_slice(reference_name_nul.as_bytes());
        push_i32(&mut bam_plain, 1000);

        let chunk_start = bam_plain.len() as u64;
        for record in records {
            bam_plain.extend_from_slice(&record);
        }
        let chunk_end = bam_plain.len() as u64;

        fs::write(bam_path, bgzf_block_bytes(&bam_plain)).unwrap();

        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"BAI\x01");
        push_i32(&mut bytes, 1);
        push_i32(&mut bytes, 1);
        push_u32(&mut bytes, 4681);
        push_i32(&mut bytes, 1);
        bytes.extend_from_slice(&chunk_start.to_le_bytes());
        bytes.extend_from_slice(&chunk_end.to_le_bytes());
        push_i32(&mut bytes, 1);
        bytes.extend_from_slice(&chunk_start.to_le_bytes());
        fs::write(bai_path, bytes).unwrap();
    }

    #[test]
    fn sam_alignment_preview_counts_reads_and_junctions() {
        let sam_path = unique_temp_path("preview.sam");
        let sam = concat!(
            "@HD\tVN:1.6\tSO:coordinate\n",
            "@SQ\tSN:chr1\tLN:1000\n",
            "read1\t0\tchr1\t100\t60\t10M\t*\t0\t0\tAAAAAAAAAA\t*\n",
            "read2\t0\tchr1\t108\t60\t6M4N6M\t*\t0\t0\tCCCCCCCCCCCC\t*\n",
            "read3\t0\tchr2\t100\t60\t10M\t*\t0\t0\tTTTTTTTTTT\t*\n"
        );
        fs::write(&sam_path, sam).unwrap();

        let json = build_alignment_preview_json_string(
            sam_path.to_string_lossy().as_ref(),
            "chr1:100-130",
        );

        fs::remove_file(&sam_path).ok();

        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"read_count\":2"));
        assert!(json.contains("\"split_read_count\":1"));
        assert!(json.contains("\"max_coverage\":2"));
        assert!(json.contains("\"junctions\":[{\"start\":114,\"end\":117,\"count\":1}]"));
    }

    #[test]
    fn bam_alignment_preview_counts_reads_and_junctions() {
        let bam_path = unique_temp_path("preview.bam");
        let bai_path = std::path::PathBuf::from(format!("{}.bai", bam_path.to_string_lossy()));
        let read1 = bam_record_bytes("read1", 0, 99, &[10u32 << 4], 10);
        let read2 = bam_record_bytes(
            "read2",
            0,
            107,
            &[(6u32 << 4), (4u32 << 4) | 3, (6u32 << 4)],
            12,
        );
        write_simple_bam_with_bai(&bam_path, &bai_path, "chr1", vec![read1, read2]);

        let json = build_alignment_preview_json_string(
            bam_path.to_string_lossy().as_ref(),
            "chr1:100-130",
        );

        fs::remove_file(&bam_path).ok();
        fs::remove_file(&bai_path).ok();

        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"read_count\":2"));
        assert!(json.contains("\"split_read_count\":1"));
        assert!(json.contains("\"max_coverage\":2"));
        assert!(json.contains("\"junctions\":[{\"start\":114,\"end\":117,\"count\":1}]"));
    }

    #[test]
    fn cram_alignment_preview_reports_pending_support() {
        let json = build_alignment_preview_json_string("/tmp/example.cram", "chr1:100-200");
        assert!(json.contains("\"ok\":false"));
        assert!(json.contains("CRAM support is still pending"));
    }

    #[test]
    fn vcf_variant_preview_summarizes_sites_and_genotypes() {
        let vcf_path = unique_temp_path("preview.vcf");
        let vcf = concat!(
            "##fileformat=VCFv4.2\n",
            "#CHROM\tPOS\tID\tREF\tALT\tQUAL\tFILTER\tINFO\tFORMAT\tTumor\tNormal\n",
            "chr1\t105\trs1\tA\tT\t63\tPASS\t.\tGT:DP\t0/1:18\t0/0:21\n",
            "chr1\t118\t.\tG\tGA\t42\tPASS\tEND=119\tGT:DP\t1/1:13\t0/1:11\n",
            "chr2\t105\trs2\tC\tG\t50\tPASS\t.\tGT:DP\t0/1:12\t0/0:20\n"
        );
        fs::write(&vcf_path, vcf).unwrap();

        let json = build_variant_preview_json_string(
            vcf_path.to_string_lossy().as_ref(),
            "chr1:100-125",
        );

        fs::remove_file(&vcf_path).ok();

        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"site_count\":2"));
        assert!(json.contains("\"sample_count\":2"));
        assert!(json.contains("\"id\":\"rs1\""));
        assert!(json.contains("\"alternate_samples\":1"));
        assert!(json.contains("\"sample\":\"Tumor\",\"genotype\":\"0/1\""));
        assert!(json.contains("\"sample\":\"Normal\",\"genotype\":\"0/1\""));
    }

    #[test]
    fn bgzip_variant_preview_summarizes_sites_and_genotypes() {
        let vcf_path = unique_temp_path("preview.vcf");
        let vcf_gz_path = unique_temp_path("preview.vcf.gz");
        let vcf = concat!(
            "##fileformat=VCFv4.2\n",
            "#CHROM\tPOS\tID\tREF\tALT\tQUAL\tFILTER\tINFO\tFORMAT\tTumor\tNormal\n",
            "chr3\t210\trs3\tC\tT\t99\tPASS\t.\tGT:DP\t0/1:20\t0/0:18\n",
            "chr3\t224\t.\tG\tA\t17\tq10\t.\tGT:DP\t1/1:9\t0/1:14\n"
        );
        fs::write(&vcf_path, vcf).unwrap();
        gzip_fixture(&vcf_path, &vcf_gz_path);

        let json = build_variant_preview_json_string(
            vcf_gz_path.to_string_lossy().as_ref(),
            "chr3:200-230",
        );

        fs::remove_file(&vcf_path).ok();
        fs::remove_file(&vcf_gz_path).ok();

        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"site_count\":2"));
        assert!(json.contains("\"sample_count\":2"));
        assert!(json.contains("\"id\":\"rs3\""));
        assert!(json.contains("\"sample\":\"Tumor\",\"genotype\":\"0/1\""));
        assert!(json.contains("\"sample\":\"Normal\",\"genotype\":\"0/1\""));
    }

    #[test]
    fn indexed_bgzf_variant_preview_reads_tabix_chunk_range() {
        let vcf_gz_path = unique_temp_path("indexed-preview.vcf.gz");
        let tbi_path = std::path::PathBuf::from(format!("{}.tbi", vcf_gz_path.to_string_lossy()));
        let indexed_block_text = concat!(
            "##fileformat=VCFv4.2\n",
            "#CHROM\tPOS\tID\tREF\tALT\tQUAL\tFILTER\tINFO\tFORMAT\tTumor\tNormal\n",
            "chr4\t215\trs4\tG\tA\t88\tPASS\t.\tGT:DP\t0/1:22\t0/0:19\n"
        );
        let indexed_block = bgzf_block_bytes(indexed_block_text.as_bytes());
        let mut bytes = indexed_block.clone();
        bytes.extend_from_slice(&[0x7f, 0x45, 0x4c, 0x46, 0x00, 0xaa, 0xbb, 0xcc]);
        fs::write(&vcf_gz_path, bytes).unwrap();
        write_simple_tabix_index(&tbi_path, "chr4", 0, indexed_block_text.len() as u64);

        let json = build_variant_preview_json_string(
            vcf_gz_path.to_string_lossy().as_ref(),
            "chr4:210-220",
        );

        fs::remove_file(&vcf_gz_path).ok();
        fs::remove_file(&tbi_path).ok();

        assert!(json.contains("\"ok\":true"));
        assert!(json.contains("\"site_count\":1"));
        assert!(json.contains("\"id\":\"rs4\""));
        assert!(json.contains("\"sample\":\"Tumor\",\"genotype\":\"0/1\""));
    }

    #[test]
    fn bcf_variant_preview_reports_pending_support() {
        let json = build_variant_preview_json_string("/tmp/example.bcf", "chr1:100-200");
        assert!(json.contains("\"ok\":false"));
        assert!(json.contains("BCF support is still pending"));
    }
}
