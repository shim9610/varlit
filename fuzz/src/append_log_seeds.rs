//! Inputs of the `append_log_faults` target: histories that reach every format
//! it knows, and the shortest ones it failed on.

/// Every policy and option through one history with each way to end.
pub fn histories() -> Vec<(String, Vec<u8>)> {
    let mut all = Vec::new();
    for policy in 0..9 {
        for bits in [0, 1, 2, 4, 8, 16, 32, 64, 128, 255] {
            for end in 14..18 {
                let mut data = vec![policy, bits, bits & 1];
                for round in 0..3 {
                    data.extend([0, 0, 3, 90, 13, 0, 9, 0, 6, 5, 13, 0, 4, 255, 10, 0, 13, 0]);
                    data.extend([1, 0, 8, 0, 5, 7, 12, 0, 18, 1, 11, 0, 7, 40, 12, 0]);
                    data.extend([end, round * 5 + 1]);
                }
                all.push((format!("history-{policy}-{bits}-{end}"), data));
            }
        }
    }
    all
}

/// Histories that found a defect of the library or of the model.
pub const FOUND: [(&str, &[u8]); 14] = [
    // Power lost after a region was created: its first chunk was cut off.
    (
        "created-region",
        &[253, 0, 8, 245, 215, 243, 255, 0, 137, 137, 137],
    ),
    // A commit whose published end was not written: a reader stays behind it.
    ("unannounced-commit", &[6, 0, 1, 0, 0, 78, 16, 248, 0, 255]),
    // An index segment written again behind its marker, and counted twice.
    (
        "segment-again",
        &[5, 255, 0, 128, 86, 76, 0, 128, 0, 0, 0, 248],
    ),
    // An anchor of an unpublished append outlived an append before it.
    (
        "anchor-past-loss",
        &[
            1, 2, 0, 3, 90, 4, 255, 1, 13, 0, 0, 0, 0, 0, 0, 0, 0, 243, 255, 237, 1, 126,
        ],
    ),
    // A failed barrier dropped the published end of a new file, which then
    // bounded no reader.
    (
        "unbounded-reader",
        &[7, 5, 7, 18, 1, 11, 0, 4, 255, 10, 0, 13],
    ),
    // After a failed barrier dropped the newest published end, the next one
    // was written over the one before it, and torn.
    (
        "only-end-overwritten",
        &[
            6, 1, 17, 0, 0, 9, 13, 0, 0, 9, 0, 18, 1, 11, 0, 7, 40, 59, 0, 14, 14,
        ],
    ),
    (
        "only-end-overwritten-2",
        &[
            6, 255, 1, 0, 0, 9, 1, 3, 0, 9, 8, 18, 1, 11, 0, 1, 0, 0, 3, 90, 0, 16, 11,
        ],
    ),
    // A writer kept a torn segment behind the newest marker and went on.
    (
        "torn-segment-kept",
        &[
            6, 255, 10, 0, 2, 0, 0, 6, 51, 151, 255, 1, 17, 8, 0, 18, 1, 11, 40, 17, 17, 0, 0, 9,
            0, 15, 0, 12, 0,
        ],
    ),
    // A header torn at a sector's end reads as a record of another type.
    (
        "header-of-another-type",
        &[0, 8, 0, 161, 0, 3, 71, 71, 17, 0, 3, 17, 17],
    ),
    // A linked commit after a failed barrier made the next open refuse what
    // a power loss left.
    (
        "linked-after-failed-barrier",
        &[8, 8, 0, 71, 198, 243, 255, 239, 1, 0, 0, 0, 0, 148, 148, 57],
    ),
    // A linked marker whose record footer was torn ended the committed part.
    (
        "linked-marker-footer",
        &[
            7, 1, 0, 0, 0, 3, 90, 9, 4, 200, 10, 0, 13, 0, 1, 0, 8, 0, 5, 7, 12, 0, 124, 124, 124,
            124, 124, 124, 124, 124, 124, 124, 124, 124, 124, 124, 124, 124, 41, 124, 3, 124, 124,
            124, 124, 124, 124, 18, 1, 11, 0, 17, 6,
        ],
    ),
    // Without commit markers a writer cannot tell what a power loss cost it.
    (
        "lost-before-an-anchor",
        &[
            1, 2, 0, 4, 255, 14, 1, 3, 255, 255, 0, 4, 255, 16, 0, 3, 210, 9, 0, 5, 252, 243, 255,
            237, 1, 2,
        ],
    ),
    // The last record lost a part of its header and its end.
    (
        "torn-header-and-end",
        &[
            255, 255, 255, 21, 1, 8, 0, 0, 0, 3, 90, 255, 185, 185, 255, 255, 255, 0, 0, 4, 1, 10,
            12, 0, 14, 255, 255, 249, 255, 255, 255, 255, 246, 255, 255, 255, 255, 255, 255, 255,
            0, 200, 13, 0, 4, 1, 10, 185, 185, 185, 185, 185, 185, 4, 255, 1, 253, 0, 0, 0, 248,
            243, 255, 237, 1,
        ],
    ),
    // A commit named stored what a failed barrier had dropped.
    (
        "commit-after-a-failed-barrier",
        &[5, 16, 255, 6, 255, 8, 255, 255, 255, 18, 1, 0, 0, 0, 3, 90],
    ),
];
