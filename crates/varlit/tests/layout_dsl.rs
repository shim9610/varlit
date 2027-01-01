use std::fs::{OpenOptions, read, remove_file, write};
use std::panic::catch_unwind;
use std::path::PathBuf;

use varlit::{
    Error, LayoutFieldValue, LayoutPlanFieldSource, LayoutPlanFieldType, LayoutPlanLen,
    LayoutPlanPartKind, LayoutPreset, LayoutTailKind, LayoutValue, SegmentRepeat, SegmentWrite,
    VarlitBlock, varlit_format,
};

/// The header flags byte of a file created with the default anchor policy:
/// anchored (bit 7), 4 KiB holes (bit 6 clear), spacing 2^(10 + 12) = 4 MiB.
const DEFAULT_ANCHOR_FLAGS: u8 = 0x80 | (22 - 10);

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 50, version = 1, kind = "fixed")]
struct NativePoint {
    x: u32,
    y: u32,
}

varlit_format! {
    pub struct NativeDefaultFormat {
        magic: b"NATV";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        // The native layout of the append log.
        log_storage: linear;
        blocks: [NativePoint];
    }
}

varlit_format! {
    pub struct NativeExplicitFormat {
        magic: b"NATV";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        log_storage: linear;
        preset: varlit_native;
        blocks: [NativePoint];
    }
}

varlit_format! {
    pub struct NativeFooterFormat {
        magic: b"NATV3";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        commit: record_footer;
        log_storage: linear;
        blocks: [NativePoint];
    }
}

varlit_format! {
    pub struct NativeChainFormat {
        magic: b"NATVC";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        index: [scan_on_open, block_offset_chain];
        blocks: [NativePoint];
    }
}

varlit_format! {
    pub format TdmsPhysicalFormat {
        magic: b"TDMS";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        extension: "tdms";
        preset: none;

        layout {
            segment TdmsSegment repeat until_eof {
                lead_in TdmsLeadIn {
                    bytes tag = b"TDSm";
                    u32 toc_mask;
                    u32 version;
                    u64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    u64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata TdmsMetadata;
                raw_region TdmsRaw;
            }
        }
    }
}

varlit_format! {
    pub format BmpPhysicalFormat {
        magic: b"BMPX";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        extension: "bmp";
        preset: none;

        layout {
            segment BitmapImage repeat once {
                lead_in BitmapHeader {
                    bytes signature = b"BM";
                    u32 file_size = finalize(target = segment_end, relative_to = segment_start);
                    u32 reserved = 0;
                    u32 pixel_data_offset = finalize(target = raw_region_start, relative_to = segment_start);
                    u32 dib_header_size = 40;
                    u32 width;
                    u32 height;
                    u16 planes = 1;
                    u16 bits_per_pixel = 24;
                    u32 compression = 0;
                    u32 image_size = finalize(target = segment_end, relative_to = raw_region_start);
                    u32 x_pixels_per_meter = 2835;
                    u32 y_pixels_per_meter = 2835;
                    u32 colors_used = 0;
                    u32 important_colors = 0;
                }

                metadata BitmapMetadata;
                raw_region BitmapPixels;
            }
        }
    }
}

varlit_format! {
    pub format FramedPhysicalFormat {
        magic: b"FRAM";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        extension: "frame";
        preset: none;

        layout {
            file_header FileHeader {
                bytes signature = b"VRV!";
                u16 header_version = 1;
            }

            segment DataSegment repeat until_eof {
                lead_in DataLeadIn {
                    bytes tag = b"SEGM";
                    u32 kind;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata DataMetadata;
                raw_region DataRaw;

                footer DataFooter {
                    bytes seal = b"END!";
                    u64 segment_len = finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}

varlit_format! {
    pub format HeaderCallerPhysicalFormat {
        magic: b"HEAD";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;
        extension: "head";
        preset: none;

        layout {
            file_header CallerHeader {
                bytes signature = b"HDCT";
                u16 kind;
            }

            segment HeaderDataSegment repeat until_eof {
                lead_in HeaderDataLeadIn {
                    bytes tag = b"DATA";
                    u32 kind;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata HeaderDataMetadata;
                raw_region HeaderDataRaw;
            }
        }
    }
}

varlit_format! {
    pub format ImplicitPhysicalFormat {
        magic: b"IMPL";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;

        layout {
            segment ImplicitSegment repeat until_eof {
                lead_in ImplicitLeadIn {
                    bytes tag = b"IMPL";
                    u32 kind;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata ImplicitMetadata;
                raw_region ImplicitRaw;
            }
        }
    }
}

varlit_format! {
    pub format MultiPhysicalFormat {
        magic: b"MULT";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;

        layout {
            segment ControlSegment repeat once {
                lead_in ControlLeadIn {
                    bytes tag = b"CTRL";
                    u16 version = 1;
                    u32 code;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata ControlMetadata;
                raw_region ControlRaw;
            }

            segment DataSegment repeat until_eof {
                lead_in DataLeadIn {
                    bytes tag = b"DATA";
                    u32 channel;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata DataMetadata;
                raw_region DataRaw;

                footer DataFooter {
                    bytes seal = b"DONE";
                    u64 segment_len = finalize(target = segment_end, relative_to = segment_start);
                }
            }
        }
    }
}

varlit_format! {
    pub format SameTagPhysicalFormat {
        magic: b"STAG";
        version: 1;
        limits {
            file_len: 8_589_934_592;
            records: 4_000_000;
            index_bytes: 536_870_912;
            scan_bytes: 8_589_934_592;
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
            segments: 4_000_000;
            matrix_dimension: 16_000_000;
            matrix_cells: 16_000_000;
            matrix_bitmap: 64_000_000;
            matrix_crc: 128_000_000;
            matrix_metadata: 268_435_456;
            matrix_slot_region: 8_589_934_592;
            mmap: 8_589_934_592;
        }
        endian: little;
        schema_hash: computed;

        layout {
            segment MetaSegment repeat until_eof {
                lead_in MetaLeadIn {
                    bytes tag = b"STAG";
                    u16 kind = 1;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata MetaMetadata;
                raw_region MetaRaw;
            }

            segment RawSegment repeat until_eof {
                lead_in RawLeadIn {
                    bytes tag = b"STAG";
                    u16 kind = 2;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata RawMetadata;
                raw_region RawRaw;
            }
        }
    }
}

include!("layout_dsl/native.rs");
include!("layout_dsl/custom.rs");
include!("layout_dsl/tdms.rs");
include!("layout_dsl/helpers.rs");
