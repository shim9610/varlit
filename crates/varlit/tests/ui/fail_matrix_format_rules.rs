//! The rules that tie a matrix block to its format's `dims` and
//! `commit: cell_bitmap { ... }`, one broken per declaration: each is
//! refused with a diagnostic at the block, dimension or category at fault.

use varlit::varlit_format;

// A matrix block in a format with no cell commit.
varlit_format! {
    pub format NoCommit {
        magic: b"MXR1";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A matrix block in a format with no dimensions.
varlit_format! {
    pub format NoDims {
        magic: b"MXR2";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A cell commit over no dimensions.
varlit_format! {
    pub format EmptyKeyspace {
        magic: b"MXR3";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A cell commit over one dimension.
varlit_format! {
    pub format OneKeyDimension {
        magic: b"MXR4";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A cell commit over a dimension `dims` does not declare.
varlit_format! {
    pub format UnknownKeyDimension {
        magic: b"MXR5";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, depth];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A matrix block over one dimension.
varlit_format! {
    pub format OneBlockDimension {
        magic: b"MXR6";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan], category = analysis) {
                value: u32,
            }
        }
    }
}

// A matrix block over a dimension `dims` does not declare.
varlit_format! {
    pub format UnknownBlockDimension {
        magic: b"MXR7";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, depth], category = analysis) {
                value: u32,
            }
        }
    }
}

// A matrix block in a category the commit does not declare.
varlit_format! {
    pub format UnknownCategory {
        magic: b"MXR8";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = review) {
                value: u32,
            }
        }
    }
}

// Two matrix blocks in one category.
varlit_format! {
    pub format SharedCategory {
        magic: b"MXR9";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
            matrix Other(id = 2, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A cell commit that names one dimension twice.
varlit_format! {
    pub format RepeatedKeyDimension {
        magic: b"MXRA";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, scan];
            categories = [analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

// A cell commit that names one category twice.
varlit_format! {
    pub format RepeatedCategory {
        magic: b"MXRB";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            record_payload: 67_108_864;
            materialized_bytes: 1_073_741_824;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
        }
        dims {
            scan: u32,
            ch: u32,
        }
        commit: cell_bitmap {
            keyspace = [scan, ch];
            categories = [analysis, analysis];
        };
        blocks {
            matrix Cell(id = 1, dims = [scan, ch], category = analysis) {
                value: u32,
            }
        }
    }
}

fn main() {}
