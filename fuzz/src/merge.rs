//! `merge_keyed_files` and `compact_keyed_files` against a model: a base and
//! deltas of puts, deletes and operations on two keyed blocks with keys in
//! common, the output a new file, an older one, or one of the inputs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use varlit::{
    Error, VarlitBlock, VarlitEmpty, VarlitFile, VarlitMerge, compact_keyed_files_with_key_limit,
    merge_keyed_files_with_key_limit, varlit_format,
};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "key")]
struct Row {
    #[varlit(field_id = 1)]
    key: u16,
    #[varlit(field_id = 2)]
    total: u64,
    #[varlit(field_id = 3)]
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct RowOp {
    #[varlit(field_id = 1)]
    add: u64,
    #[varlit(field_id = 2)]
    byte: u8,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable", key = "key")]
struct Tag {
    #[varlit(field_id = 1)]
    key: u16,
    #[varlit(field_id = 2)]
    text: String,
}

impl VarlitMerge for Row {
    type Op = RowOp;

    fn apply_op(&mut self, op: RowOp) -> varlit::Result<()> {
        // Neither commutes with the other, so an order that is wrong shows.
        self.total = self.total.wrapping_mul(3).wrapping_add(op.add);
        self.bytes.push(op.byte);
        Ok(())
    }
}

impl VarlitMerge for Tag {
    type Op = RowOp;

    fn apply_op(&mut self, op: RowOp) -> varlit::Result<()> {
        self.text.push(char::from(b'a' + op.byte % 26));
        Ok(())
    }
}

varlit_format! {
    struct FuzzMergeFormat {
        magic: b"FZMERGE1";
        version: 1;
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        blocks: [Row, RowOp, Tag];
    }
}

fn row(key: u16, total: u64, len: usize) -> Row {
    Row {
        key,
        total,
        bytes: (0..len).map(|at| (total as usize ^ at) as u8).collect(),
    }
}

/// What the merge must give, and whether it must fail instead.
#[derive(Default)]
struct Model {
    rows: BTreeMap<u16, Option<Row>>,
    orphan: bool,
}

/// Runs one input: a byte for the call, one for the inputs, then three bytes
/// for each record.
pub fn run(data: &[u8]) {
    let [call, inputs, operations @ ..] = data else {
        return;
    };
    let dir = tempfile::tempdir().expect("a scratch directory");
    let spec = FuzzMergeFormat::spec();
    let operations = operations.as_chunks::<3>().0;
    let operations = &operations[..operations.len().min(120)];
    let files = 1 + usize::from(inputs % 4);
    let each = operations.len().div_ceil(files).max(1);
    let mut model = Model::default();
    let mut paths: Vec<PathBuf> = Vec::new();
    for index in 0..files {
        let path = dir.path().join(format!("input-{index}.varlit"));
        let mut file = VarlitFile::create(spec, &path).expect("a new file");
        for (step, [op, key, arg]) in operations
            .iter()
            .skip(index * each)
            .take(each)
            .copied()
            .enumerate()
        {
            let key = u16::from(key % 24);
            let total = (index * each + step) as u64 + 1;
            match op % 8 {
                0..=2 => {
                    let len = usize::from(arg) * usize::from(1 + op / 32);
                    let put = row(key, total, len);
                    file.push_keyed(&put).expect("a push");
                    model.rows.insert(key, Some(put));
                }
                3 => {
                    file.delete::<Row>(&key).expect("a delete");
                    model.rows.insert(key, None);
                }
                4 | 5 => {
                    let change = RowOp {
                        add: total,
                        byte: arg,
                    };
                    file.push_op::<Row>(&key, &change).expect("an operation");
                    match model.rows.get_mut(&key) {
                        Some(Some(there)) => there.apply_op(change).expect("applied"),
                        _ => model.orphan = true,
                    }
                }
                6 => {
                    file.push_keyed(&Tag {
                        key,
                        text: "t".repeat(usize::from(arg)),
                    })
                    .expect("a push");
                }
                _ => {
                    file.delete::<Tag>(&key).expect("a delete");
                }
            }
        }
        file.close().expect("a close");
        paths.push(path);
    }

    let output = match call >> 1 & 3 {
        0 => paths[0].clone(),
        1 => paths[files - 1].clone(),
        2 => {
            // An older result, longer than most.
            let older = dir.path().join("output.varlit");
            let mut file = VarlitFile::create(spec, &older).expect("a new file");
            for key in 0..30 {
                file.push_keyed(&row(key + 100, 0, 500)).expect("a push");
            }
            file.close().expect("a close");
            older
        }
        _ => dir.path().join("output.varlit"),
    };
    let limit = match call >> 3 & 3 {
        0 => u64::from(call >> 5) * 4,
        _ => u64::MAX,
    };
    let read = |path: &PathBuf| std::fs::read(path).ok();
    let before: Vec<_> = paths.iter().chain([&output]).map(&read).collect();
    let merge = if call & 1 == 0 {
        merge_keyed_files_with_key_limit::<Row, PathBuf>
    } else {
        compact_keyed_files_with_key_limit::<Row, PathBuf>
    };
    let result = merge(spec, paths[0].clone(), &paths[1..], output.clone(), limit);
    let after: Vec<_> = paths.iter().chain([&output]).map(&read).collect();
    match result {
        Ok(()) => {
            assert!(!model.orphan, "an operation on no value was merged");
            assert!(
                model.rows.len() as u64 <= limit,
                "{} keys under a limit of {limit}",
                model.rows.len()
            );
            for (path, (before, after)) in paths.iter().zip(before.iter().zip(&after)) {
                assert!(*path == output || before == after, "an input changed");
            }
            let file = VarlitFile::open_readonly(spec, &output).expect("the output");
            file.verify_all().expect("a sound output");
            let rows = file.keyed_blocks::<Row>().expect("the rows");
            let live: BTreeMap<_, _> = model
                .rows
                .iter()
                .filter_map(|(key, row)| Some((key, row.as_ref()?)))
                .collect();
            assert_eq!(rows.len(), live.len());
            let mut out = Row::empty();
            for (key, row) in live {
                assert!(rows.get(key, &mut out).expect("a read"), "key {key} lost");
                assert_eq!(&out, row);
            }
            // The output takes more.
            drop(file);
            let mut file = VarlitFile::open(spec, &output).expect("a writer");
            file.push_keyed(&row(7, 7, 7)).expect("a push");
            file.close().expect("a close");
        }
        Err(error) => {
            let named = match error {
                Error::LimitExceeded { .. } => model.rows.len() as u64 > limit || model.orphan,
                _ => model.orphan,
            };
            assert!(named, "refused with {error:?}");
            assert!(before == after, "a refused merge changed a file");
        }
    }
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .expect("the directory")
        .map(|entry| entry.expect("an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("input-") && !name.starts_with("output.varlit"))
        .collect();
    left.sort();
    assert!(left.is_empty(), "files left behind: {left:?}");
}

/// Inputs for the corpus and the tests.
pub fn seeds() -> Vec<(String, Vec<u8>)> {
    let mut all = Vec::new();
    for call in 0..32u8 {
        for orphan in [false, true] {
            let mut data = vec![call | 0x60, call];
            for step in 0..60u8 {
                let op = [0, 4, 6, 3, 1, 5, 7, 2][usize::from(step % 8)];
                // Operations follow a put of their key, or do not.
                let key = if orphan { step } else { step / 2 * 2 };
                data.extend([op, key.wrapping_mul(call | 1), step * 4]);
            }
            all.push((format!("merge-{call}-{orphan}"), data));
        }
    }
    all
}

#[cfg(test)]
mod tests {
    #[test]
    fn merges_match_the_model() {
        for (_, data) in super::seeds() {
            super::run(&data);
        }
    }
}
