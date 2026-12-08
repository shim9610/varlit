// TDMS compatibility encoders and decoders, byte readers and temporary paths
// shared by the layout tests.

// Included by `layout_dsl.rs`, whose module it shares.

const TDMS_VERSION: u32 = 4713;
const TDMS_TOC_METADATA: u32 = 1 << 1;
const TDMS_TOC_NEW_OBJECT_LIST: u32 = 1 << 2;
const TDMS_TOC_RAW_DATA: u32 = 1 << 3;
const TDMS_RAW_INDEX_NONE: u32 = 0xFFFF_FFFF;
const TDMS_RAW_INDEX_LEN: u32 = 20;
const TDMS_TYPE_I64: u32 = 4;
const TDMS_TYPE_DOUBLE_FLOAT: u32 = 10;
const TDMS_TYPE_STRING: u32 = 0x20;

#[derive(Clone, Debug, PartialEq)]
struct TdmsCompatMetadata {
    objects: Vec<TdmsCompatObject>,
}

#[derive(Clone, Debug, PartialEq)]
struct TdmsCompatObject {
    path: String,
    raw_data_index: TdmsRawDataIndex,
    properties: Vec<TdmsCompatProperty>,
}

#[derive(Clone, Debug, PartialEq)]
enum TdmsRawDataIndex {
    None,
    New {
        data_type: u32,
        dimensions: u32,
        values: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum TdmsCompatProperty {
    String { name: String, value: String },
    I64 { name: String, value: i64 },
    F64 { name: String, value: f64 },
}

fn encode_tdms_compat_metadata(metadata: &TdmsCompatMetadata) -> Vec<u8> {
    let mut bytes = Vec::new();
    push_u32(&mut bytes, metadata.objects.len() as u32);
    for object in &metadata.objects {
        push_tdms_string(&mut bytes, &object.path);
        push_tdms_raw_index(&mut bytes, &object.raw_data_index);
        push_u32(&mut bytes, object.properties.len() as u32);
        for property in &object.properties {
            match property {
                TdmsCompatProperty::String { name, value } => {
                    push_tdms_string(&mut bytes, name);
                    push_u32(&mut bytes, TDMS_TYPE_STRING);
                    push_tdms_string(&mut bytes, value);
                }
                TdmsCompatProperty::I64 { name, value } => {
                    push_tdms_string(&mut bytes, name);
                    push_u32(&mut bytes, TDMS_TYPE_I64);
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                TdmsCompatProperty::F64 { name, value } => {
                    push_tdms_string(&mut bytes, name);
                    push_u32(&mut bytes, TDMS_TYPE_DOUBLE_FLOAT);
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
    }
    bytes
}

fn push_tdms_raw_index(bytes: &mut Vec<u8>, index: &TdmsRawDataIndex) {
    match index {
        TdmsRawDataIndex::None => push_u32(bytes, TDMS_RAW_INDEX_NONE),
        TdmsRawDataIndex::New {
            data_type,
            dimensions,
            values,
        } => {
            push_u32(bytes, TDMS_RAW_INDEX_LEN);
            push_u32(bytes, *data_type);
            push_u32(bytes, *dimensions);
            push_u64(bytes, *values);
        }
    }
}

fn decode_tdms_compat_metadata(bytes: &[u8]) -> TdmsCompatMetadata {
    let mut cursor = TdmsCompatCursor { bytes, position: 0 };
    let objects = (0..cursor.u32())
        .map(|_| {
            let path = cursor.string();
            let raw_data_index = cursor.raw_data_index();
            let properties = (0..cursor.u32())
                .map(|_| {
                    let name = cursor.string();
                    match cursor.u32() {
                        TDMS_TYPE_STRING => TdmsCompatProperty::String {
                            name,
                            value: cursor.string(),
                        },
                        TDMS_TYPE_I64 => TdmsCompatProperty::I64 {
                            name,
                            value: cursor.i64(),
                        },
                        TDMS_TYPE_DOUBLE_FLOAT => TdmsCompatProperty::F64 {
                            name,
                            value: cursor.f64(),
                        },
                        other => panic!("unknown TDMS property type {other}"),
                    }
                })
                .collect();
            TdmsCompatObject {
                path,
                raw_data_index,
                properties,
            }
        })
        .collect();
    assert_eq!(cursor.remaining(), 0);
    TdmsCompatMetadata { objects }
}

struct TdmsCompatCursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> TdmsCompatCursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn bytes(&mut self, len: usize) -> &'a [u8] {
        let end = self.position + len;
        assert!(end <= self.bytes.len(), "TDMS metadata is truncated");
        let value = &self.bytes[self.position..end];
        self.position = end;
        value
    }

    fn u32(&mut self) -> u32 {
        let mut value = [0; 4];
        value.copy_from_slice(self.bytes(4));
        u32::from_le_bytes(value)
    }

    fn u64(&mut self) -> u64 {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(8));
        u64::from_le_bytes(value)
    }

    fn i64(&mut self) -> i64 {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(8));
        i64::from_le_bytes(value)
    }

    fn f64(&mut self) -> f64 {
        let mut value = [0; 8];
        value.copy_from_slice(self.bytes(8));
        f64::from_le_bytes(value)
    }

    fn string(&mut self) -> String {
        let len = self.u32() as usize;
        String::from_utf8(self.bytes(len).to_vec()).expect("TDMS metadata string is UTF-8")
    }

    fn raw_data_index(&mut self) -> TdmsRawDataIndex {
        match self.u32() {
            TDMS_RAW_INDEX_NONE => TdmsRawDataIndex::None,
            TDMS_RAW_INDEX_LEN => TdmsRawDataIndex::New {
                data_type: self.u32(),
                dimensions: self.u32(),
                values: self.u64(),
            },
            other => panic!("unsupported TDMS raw data index length {other}"),
        }
    }
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_tdms_string(bytes: &mut Vec<u8>, value: &str) {
    let value = value.as_bytes();
    push_u32(
        bytes,
        u32::try_from(value.len()).expect("TDMS string fits u32"),
    );
    bytes.extend_from_slice(value);
}

fn f64_bytes(values: &[f64]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn f64_values(bytes: &[u8]) -> Vec<f64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|value| f64::from_le_bytes(*value))
        .collect()
}

fn s(value: &str) -> String {
    value.to_string()
}

fn control_segment_bytes(code: u32, metadata: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"CTRL");
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&code.to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as i64).to_le_bytes());
    bytes.extend_from_slice(&(metadata.len() as i64).to_le_bytes());
    bytes.extend_from_slice(metadata);
    bytes
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    let mut value = [0; 2];
    value.copy_from_slice(&bytes[offset..offset + 2]);
    u16::from_le_bytes(value)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    let mut value = [0; 4];
    value.copy_from_slice(&bytes[offset..offset + 4]);
    u32::from_le_bytes(value)
}

fn i64_at(bytes: &[u8], offset: usize) -> i64 {
    let mut value = [0; 8];
    value.copy_from_slice(&bytes[offset..offset + 8]);
    i64::from_le_bytes(value)
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    let mut value = [0; 8];
    value.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(value)
}

struct TempPath {
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TempPath {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl AsRef<std::path::Path> for TempPath {
    fn as_ref(&self) -> &std::path::Path {
        &self.path
    }
}

fn temp_path(name: &str) -> TempPath {
    let dir = tempfile::tempdir().expect("create per-test temp directory");
    let path = dir
        .path()
        .join(format!("varlit_{name}_{}.bin", std::process::id()));
    TempPath { path, _dir: dir }
}

fn cleanup(path: &PathBuf) {
    let _ = remove_file(path);
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    let _ = remove_file(PathBuf::from(lock));
}

/// Runs a read that fills a caller's buffer and returns the buffer.
fn read_bytes(fill: impl FnOnce(&mut Vec<u8>) -> varlit::Result<()>) -> varlit::Result<Vec<u8>> {
    let mut out = Vec::new();
    fill(&mut out)?;
    Ok(out)
}
