//! Generated layout and stream handles wrap an inner handle only when it was
//! opened with their own format's spec: another magic is refused with
//! `Error::InvalidMagic`, the same magic with another schema with
//! `Error::SchemaHashMismatch`. Limits are not schema and may differ.

#![allow(deprecated)] // exercises the deprecated stream handles

use varlit::{
    Error, ResourceLimits, StreamOptions, VarlitStreamReader, VarlitStreamWriter, varlit_format,
};

varlit_format! {
    pub format FromInnerLayout {
        magic: b"GFIL";
        version: 1;
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            segment Part repeat until_eof {
                lead_in PartLeadIn {
                    bytes tag = b"PART";
                    u32 kind;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata PartMetadata;
                raw_region PartRaw;
            }
        }
    }
}

varlit_format! {
    pub format OtherLayout {
        magic: b"GFIM";
        version: 1;
        endian: little;
        schema_hash: computed;
        preset: none;

        layout {
            segment Part repeat until_eof {
                lead_in PartLeadIn {
                    bytes tag = b"PART";
                    u32 kind;
                    i64 next_segment_offset = finalize(target = segment_end, relative_to = after_lead_in);
                    i64 raw_data_offset = finalize(target = raw_region_start, relative_to = after_lead_in);
                }

                metadata PartMetadata;
                raw_region PartRaw;
            }
        }
    }
}

varlit_format! {
    pub format FromInnerStream {
        magic: b"GFIS";
        version: 1;
        blocks {
            fixed Tick(id = 1) {
                value: u64,
            }
        }
    }
}

varlit_format! {
    pub format OtherStream {
        magic: b"GFIT";
        version: 1;
        blocks {
            fixed Tock(id = 1) {
                value: u64,
            }
        }
    }
}

#[test]
fn generated_layout_from_inner_refuses_another_formats_handle() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let own = dir.path().join("own.gfil");
    FromInnerLayout::create_layout_writer(&own)?.flush()?;

    // Its own spec, with other limits, is accepted.
    let limited = FromInnerLayout::spec().with_resource_limits(ResourceLimits::STANDARD);
    let reader = FromInnerLayoutLayoutReader::from_inner(limited.open_layout_reader(&own)?)?;
    assert_eq!(reader.segment_count(), 0);
    drop(reader);
    let writer = FromInnerLayoutLayoutWriter::from_inner(limited.open_layout_writer(&own)?)?;
    drop(writer);

    // Another magic.
    let other = dir.path().join("other.gfim");
    OtherLayout::create_layout_writer(&other)?.flush()?;
    assert!(matches!(
        FromInnerLayoutLayoutReader::from_inner(OtherLayout::spec().open_layout_reader(&other)?),
        Err(Error::InvalidMagic)
    ));
    assert!(matches!(
        FromInnerLayoutLayoutWriter::from_inner(OtherLayout::spec().open_layout_writer(&other)?),
        Err(Error::InvalidMagic)
    ));

    // The same magic with another schema.
    let renamed = FromInnerLayout::spec().with_version(2);
    let renamed_path = dir.path().join("renamed.gfil");
    renamed.create_layout_writer(&renamed_path)?.flush()?;
    assert!(matches!(
        FromInnerLayoutLayoutReader::from_inner(renamed.open_layout_reader(&renamed_path)?),
        Err(Error::SchemaHashMismatch { .. })
    ));
    assert!(matches!(
        FromInnerLayoutLayoutWriter::from_inner(renamed.open_layout_writer(&renamed_path)?),
        Err(Error::SchemaHashMismatch { .. })
    ));
    Ok(())
}

#[test]
fn generated_stream_from_inner_refuses_another_formats_handle() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let options = StreamOptions::default();
    let own = dir.path().join("own.stream");
    let mut writer = FromInnerStream::create_stream_writer(&own, options)?;
    writer.push_tick(&Tick { value: 7 })?;
    writer.into_inner().close()?;

    // A handle opened directly with the format's own spec is accepted, and
    // reports that spec.
    let inner = VarlitStreamReader::open(FromInnerStream::spec(), &own, options)?;
    assert_eq!(inner.spec().magic(), FromInnerStream::spec().magic());
    let reader = FromInnerStreamStreamReader::from_inner(inner)?;
    assert_eq!(reader.committed_len(), reader.into_inner().committed_len());
    let inner = VarlitStreamWriter::open(FromInnerStream::spec(), &own, options)?;
    assert_eq!(
        inner.spec().computed_schema_hash(),
        FromInnerStream::spec().computed_schema_hash()
    );
    FromInnerStreamStreamWriter::from_inner(inner)?
        .into_inner()
        .close()?;

    // Another magic.
    let other = dir.path().join("other.stream");
    OtherStream::create_stream_writer(&other, options)?
        .into_inner()
        .close()?;
    assert!(matches!(
        FromInnerStreamStreamReader::from_inner(VarlitStreamReader::open(
            OtherStream::spec(),
            &other,
            options
        )?),
        Err(Error::InvalidMagic)
    ));
    let refused = VarlitStreamWriter::open(OtherStream::spec(), &other, options)?;
    assert!(matches!(
        FromInnerStreamStreamWriter::from_inner(refused),
        Err(Error::InvalidMagic)
    ));

    // The same magic with another schema.
    let renamed = FromInnerStream::spec().with_version(2);
    let renamed_path = dir.path().join("renamed.stream");
    VarlitStreamWriter::create(renamed, &renamed_path, options)?.close()?;
    assert!(matches!(
        FromInnerStreamStreamReader::from_inner(VarlitStreamReader::open(
            renamed,
            &renamed_path,
            options
        )?),
        Err(Error::SchemaHashMismatch { .. })
    ));
    let refused = VarlitStreamWriter::open(renamed, &renamed_path, options)?;
    assert!(matches!(
        FromInnerStreamStreamWriter::from_inner(refused),
        Err(Error::SchemaHashMismatch { .. })
    ));
    Ok(())
}
