#[path = "support/pages.rs"]
mod pages;

// These keys are synthetic fixture identifiers, never real user identities.
use std::fs::{read_dir, remove_file};
use std::path::PathBuf;

use varlit::{
    ReadLimits, VarlitBlock, VarlitFile, VarlitMerge, compact_keyed_file, compact_keyed_files,
    merge_keyed_files, varlit_format,
};

use varlit::__private::{OP_BLOCK_ID, TOMBSTONE_BLOCK_ID};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Point {
    x: u32,
    y: u32,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable", key = "fixture_key, region")]
struct User {
    #[varlit(field_id = 1)]
    fixture_key: u64,
    #[varlit(field_id = 2)]
    region: u16,
    #[varlit(field_id = 3)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 2, kind = "variable", key = "fixture_key, region")]
struct UserV2 {
    #[varlit(field_id = 1)]
    fixture_key: u64,
    #[varlit(field_id = 2)]
    region: u16,
    #[varlit(field_id = 3)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable")]
struct UserOp {
    #[varlit(field_id = 1)]
    rename_to: String,
}

impl VarlitMerge for User {
    type Op = UserOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.rename_to;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "fixed")]
struct Nested {
    point: Point,
    score: i32,
}

varlit_format! {
    pub struct TestFormat {
        magic: b"TVARVE";
        version: 1;
        endian: little;
        blocks: [Point, User, UserOp, Nested];
    }
}

varlit_format! {
    pub struct TestFormatV2 {
        magic: b"TVARVE";
        version: 1;
        endian: little;
        blocks: [UserV2];
    }
}

#[test]
fn fixed_variable_nested_roundtrip_and_lazy_collections() -> varlit::Result<()> {
    let path = temp_path("roundtrip");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&Point { x: 10, y: 20 })?;
        file.push(&User {
            fixture_key: 7,
            region: 82,
            name: "first".to_string(),
        })?;
        file.push(&Nested {
            point: Point { x: 1, y: 2 },
            score: -5,
        })?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&path)?;
    let points = crate::pages::all_blocks!(file, Point)?;
    assert_eq!(points.len(), 1);
    assert_eq!(opt(|o| points.get(0, o))?, Some(Point { x: 10, y: 20 }));

    let users = file.keyed_blocks::<User>()?;
    assert_eq!(
        opt(|o| users.get(&(7, 82), o))?,
        Some(User {
            fixture_key: 7,
            region: 82,
            name: "first".to_string(),
        })
    );

    let nested = crate::pages::all_blocks!(file, Nested)?;
    assert_eq!(
        opt(|o| nested.get(0, o))?,
        Some(Nested {
            point: Point { x: 1, y: 2 },
            score: -5,
        })
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn low_level_native_entrypoints_resolve_missing_runtime_policy() -> varlit::Result<()> {
    let path = temp_path("low_level_missing_limits");
    cleanup(&path);

    let mut file = VarlitFile::create(TestFormat::spec(), &path)?;
    file.push(&Point { x: 1, y: 2 })?;
    file.flush()?;
    drop(file);

    let file = VarlitFile::open_readonly(TestFormat::spec(), &path)?;
    assert_eq!(
        file.spec().read_limits().max_records,
        varlit::ReadLimit::Finite(u64::MAX)
    );
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, Point)?.get(0, o))?,
        Some(Point { x: 1, y: 2 })
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn reader_writer_handles_cover_common_workflow() -> varlit::Result<()> {
    let path = temp_path("reader_writer_handles");
    cleanup(&path);

    {
        let mut writer = TestFormat::create_writer(&path)?;
        assert_eq!(writer.mode(), varlit::OpenMode::ReadWrite);
        writer.push(&Point { x: 44, y: 55 })?;
        writer.push(&User {
            fixture_key: 8,
            region: 1,
            name: "handle".to_string(),
        })?;
        writer.flush()?;
    }

    let reader = TestFormat::open_reader(&path)?;
    assert_eq!(reader.mode(), varlit::OpenMode::ReadOnly);
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(reader, Point)?.get(0, o))?,
        Some(Point { x: 44, y: 55 })
    );
    assert_eq!(
        opt(|o| reader.keyed_blocks::<User>()?.get(&(8, 1), o))?,
        Some(User {
            fixture_key: 8,
            region: 1,
            name: "handle".to_string(),
        })
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn fixed_replace_publishes_copy_on_write_generation() -> varlit::Result<()> {
    let path = temp_path("replace");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&Point { x: 1, y: 2 })?;
        file.replace(0, &Point { x: 3, y: 4 })?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&path)?;
    let points = crate::pages::all_blocks!(file, Point)?;
    assert_eq!(opt(|o| points.get(0, o))?, Some(Point { x: 3, y: 4 }));

    cleanup(&path);
    Ok(())
}

#[test]
fn variable_replace_rewrite_preserves_records_and_cleans_temp() -> varlit::Result<()> {
    let path = temp_path("rewrite_variable");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&Point { x: 1, y: 2 })?;
        file.push(&User {
            fixture_key: 7,
            region: 82,
            name: "old".to_string(),
        })?;
        file.push(&Nested {
            point: Point { x: 3, y: 4 },
            score: 5,
        })?;
        file.replace(
            0,
            &User {
                fixture_key: 7,
                region: 82,
                name: "replacement with a different payload size".to_string(),
            },
        )?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&path)?;
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, Point)?.get(0, o))?,
        Some(Point { x: 1, y: 2 })
    );
    assert_eq!(
        opt(|o| crate::pages::all_blocks!(file, Nested)?.get(0, o))?,
        Some(Nested {
            point: Point { x: 3, y: 4 },
            score: 5,
        })
    );
    assert_eq!(
        opt(|o| file.keyed_blocks::<User>()?.get(&(7, 82), o))?,
        Some(User {
            fixture_key: 7,
            region: 82,
            name: "replacement with a different payload size".to_string(),
        })
    );

    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let leaked_temp = read_dir(parent)?
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.contains("rewrite_variable") && name.contains(".rewrite.")
        });
    assert!(!leaked_temp);

    cleanup(&path);
    Ok(())
}

#[test]
fn native_replace_block_resizes_preserves_sequence_and_rejects_key_changes() -> varlit::Result<()> {
    let path = temp_path("native_replace_block");
    cleanup(&path);

    let mut file = TestFormat::create(&path)?;
    file.push(&User {
        fixture_key: 7,
        region: 82,
        name: "old".to_string(),
    })?;
    file.push(&Point { x: 10, y: 20 })?;
    let old_reader = TestFormat::open_readonly(&path)?;

    let grown = file.replace_block(
        0,
        &User {
            fixture_key: 7,
            region: 82,
            name: "a substantially longer replacement value".to_string(),
        },
    )?;
    assert_eq!(grown.sequence, 0);
    assert!(grown.new_physical_len > grown.old_physical_len);
    assert_eq!(crate::pages::all_entries!(file)[1].sequence(), 1);
    assert_eq!(
        opt(|o| old_reader.keyed_blocks::<User>()?.get(&(7, 82), o))?,
        Some(User {
            fixture_key: 7,
            region: 82,
            name: "old".to_string(),
        })
    );

    let shrunk = file.replace_block(
        0,
        &User {
            fixture_key: 7,
            region: 82,
            name: "x".to_string(),
        },
    )?;
    assert_eq!(shrunk.sequence, 0);
    assert!(shrunk.new_physical_len < shrunk.old_physical_len);
    assert!(matches!(
        file.replace_block(
            0,
            &User {
                fixture_key: 8,
                region: 82,
                name: "different key".to_string(),
            },
        ),
        Err(varlit::Error::ReplacementKeyMismatch)
    ));

    let reopened = TestFormat::open_readonly(&path)?;
    assert_eq!(
        opt(|o| reopened.keyed_blocks::<User>()?.get(&(7, 82), o))?,
        Some(User {
            fixture_key: 7,
            region: 82,
            name: "x".to_string(),
        })
    );
    assert_eq!(
        opt(|o| reopened.keyed_blocks::<User>()?.get(&(8, 82), o))?,
        None
    );

    cleanup(&path);
    Ok(())
}

#[test]
fn native_replace_block_honors_materialization_budget_before_decode() -> varlit::Result<()> {
    let path = temp_path("replace_materialization_budget");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&User {
            fixture_key: 7,
            region: 82,
            name: "payload larger than one byte".to_string(),
        })?;
        file.flush()?;
    }

    let limits = ReadLimits::missing().with_max_materialized_bytes(1);
    let mut file = TestFormat::open_writer_with_resource_limits(&path, limits)?;
    assert!(matches!(
        file.replace_block(
            0,
            &User {
                fixture_key: 7,
                region: 82,
                name: "replacement".to_string(),
            },
        ),
        Err(varlit::Error::LimitExceeded {
            resource: "materialized bytes",
            ..
        })
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn typed_decode_charges_nested_allocations_to_handle_budget() -> varlit::Result<()> {
    let path = temp_path("nested_decode_materialization_budget");
    cleanup(&path);
    let value = User {
        fixture_key: 7,
        region: 82,
        name: "nested allocation amplification".repeat(8),
    };

    let payload_len = {
        let mut file = TestFormat::create(&path)?;
        file.push(&value)?;
        file.flush()?;
        crate::pages::all_entries!(file)[0].payload_len()
    };
    let limits = ReadLimits::missing()
        .with_max_materialized_bytes(payload_len + value.name.len() as u64 - 1);
    let file = TestFormat::open_readonly_with_resource_limits(&path, limits)?;
    assert!(matches!(
        opt(|o| crate::pages::all_blocks!(file, User)?.get(0, o)),
        Err(varlit::Error::LimitExceeded {
            resource: "string",
            actual,
            limit,
        })
        if actual == value.name.len() as u64 && limit == value.name.len() as u64 - 1
    ));

    cleanup(&path);
    Ok(())
}

#[test]
fn replacement_keeps_older_put_behind_later_keyed_events() -> varlit::Result<()> {
    let path = temp_path("replacement_sequence_order");
    cleanup(&path);

    let mut file = TestFormat::create(&path)?;
    file.push(&User {
        fixture_key: 1,
        region: 82,
        name: "old-put".into(),
    })?;
    file.push(&User {
        fixture_key: 1,
        region: 82,
        name: "later-put".into(),
    })?;
    file.push(&User {
        fixture_key: 2,
        region: 82,
        name: "before-op".into(),
    })?;
    file.push_op::<User>(
        &(2, 82),
        &UserOp {
            rename_to: "after-op".into(),
        },
    )?;
    file.push(&User {
        fixture_key: 3,
        region: 82,
        name: "before-delete".into(),
    })?;
    file.delete::<User>(&(3, 82))?;

    file.replace_block(
        0,
        &User {
            fixture_key: 1,
            region: 82,
            name: "replacement-must-stay-old".into(),
        },
    )?;
    file.replace_block(
        2,
        &User {
            fixture_key: 2,
            region: 82,
            name: "replacement-before-op".into(),
        },
    )?;
    file.replace_block(
        3,
        &User {
            fixture_key: 3,
            region: 82,
            name: "replacement-before-delete".into(),
        },
    )?;

    let state = file.materialized_keyed_blocks::<User>()?;
    assert_eq!(
        state.get(&(1, 82)).map(|user| user.name.as_str()),
        Some("later-put")
    );
    assert_eq!(
        state.get(&(2, 82)).map(|user| user.name.as_str()),
        Some("after-op")
    );
    assert!(!state.contains_key(&(3, 82)));

    cleanup(&path);
    Ok(())
}

#[test]
fn keyed_merge_applies_put_op_and_tombstone_by_sequence() -> varlit::Result<()> {
    let base = temp_path("base");
    let delta = temp_path("delta");
    let output = temp_path("merged");
    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);

    {
        let mut file = TestFormat::create(&base)?;
        file.push(&User {
            fixture_key: 1,
            region: 82,
            name: "base".to_string(),
        })?;
        file.push(&User {
            fixture_key: 2,
            region: 82,
            name: "delete-me".to_string(),
        })?;
        file.flush()?;
    }

    {
        let mut file = TestFormat::create(&delta)?;
        file.push_op::<User>(
            &(1, 82),
            &UserOp {
                rename_to: "renamed".to_string(),
            },
        )?;
        file.delete::<User>(&(2, 82))?;
        file.push(&User {
            fixture_key: 3,
            region: 82,
            name: "new".to_string(),
        })?;
        file.flush()?;
    }

    merge_keyed_files::<User, _>(TestFormat::spec(), &base, &[&delta], &output)?;
    let merged = TestFormat::open_readonly(&output)?;
    let users = merged.keyed_blocks::<User>()?;
    assert_eq!(users.len(), 2);
    assert_eq!(
        opt(|o| users.get(&(1, 82), o))?,
        Some(User {
            fixture_key: 1,
            region: 82,
            name: "renamed".to_string(),
        })
    );
    assert_eq!(opt(|o| users.get(&(2, 82), o))?, None);
    assert_eq!(
        opt(|o| users.get(&(3, 82), o))?,
        Some(User {
            fixture_key: 3,
            region: 82,
            name: "new".to_string(),
        })
    );

    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);
    Ok(())
}

#[test]
fn merge_uses_shard_order_before_local_sequence() -> varlit::Result<()> {
    let base = temp_path("base_order");
    let delta = temp_path("delta_order");
    let output = temp_path("merged_order");
    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);

    {
        let mut file = TestFormat::create(&base)?;
        for index in 0..5 {
            file.push(&User {
                fixture_key: 9,
                region: 82,
                name: format!("base-{index}"),
            })?;
        }
        file.flush()?;
    }

    {
        let mut file = TestFormat::create(&delta)?;
        file.delete::<User>(&(9, 82))?;
        file.flush()?;
    }

    merge_keyed_files::<User, _>(TestFormat::spec(), &base, &[&delta], &output)?;
    let merged = TestFormat::open_readonly(&output)?;
    assert_eq!(
        opt(|o| merged.keyed_blocks::<User>()?.get(&(9, 82), o))?,
        None
    );

    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);
    Ok(())
}

#[test]
fn materialized_keyed_blocks_apply_same_file_ops_and_tombstones() -> varlit::Result<()> {
    let path = temp_path("materialized_state");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&User {
            fixture_key: 10,
            region: 82,
            name: "start".to_string(),
        })?;
        file.push_op::<User>(
            &(10, 82),
            &UserOp {
                rename_to: "after-op".to_string(),
            },
        )?;
        file.push(&User {
            fixture_key: 11,
            region: 82,
            name: "remove".to_string(),
        })?;
        file.delete::<User>(&(11, 82))?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&path)?;
    let state = file.materialized_keyed_blocks::<User>()?;
    assert_eq!(state.len(), 1);
    assert_eq!(
        state.get(&(10, 82)).map(|user| user.name.as_str()),
        Some("after-op")
    );
    assert!(!state.contains_key(&(11, 82)));

    cleanup(&path);
    Ok(())
}

#[test]
fn keyed_blocks_hide_same_file_tombstoned_keys() -> varlit::Result<()> {
    let path = temp_path("keyed_blocks_tombstone");
    cleanup(&path);

    {
        let mut file = TestFormat::create(&path)?;
        file.push(&User {
            fixture_key: 12,
            region: 82,
            name: "remove".to_string(),
        })?;
        file.delete::<User>(&(12, 82))?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&path)?;
    let users = file.keyed_blocks::<User>()?;
    assert_eq!(users.len(), 0);
    assert_eq!(opt(|o| users.get(&(12, 82), o))?, None);
    assert_eq!(users.as_blocks().len(), 1);

    cleanup(&path);
    Ok(())
}

#[test]
fn compact_keyed_file_writes_only_final_keyed_state() -> varlit::Result<()> {
    let input = temp_path("compact_input");
    let output = temp_path("compact_output");
    cleanup(&input);
    cleanup(&output);

    {
        let mut file = TestFormat::create(&input)?;
        file.push(&Point { x: 99, y: 100 })?;
        file.push(&User {
            fixture_key: 20,
            region: 82,
            name: "start".to_string(),
        })?;
        file.push_op::<User>(
            &(20, 82),
            &UserOp {
                rename_to: "after-op".to_string(),
            },
        )?;
        file.push(&User {
            fixture_key: 21,
            region: 82,
            name: "remove".to_string(),
        })?;
        file.delete::<User>(&(21, 82))?;
        file.push(&User {
            fixture_key: 22,
            region: 82,
            name: "final".to_string(),
        })?;
        file.flush()?;
    }
    {
        let mut stale = TestFormat::create(&output)?;
        stale.push(&Point { x: 1, y: 1 })?;
        stale.flush()?;
    }

    compact_keyed_file::<User, _>(TestFormat::spec(), &input, &output)?;

    let compacted = TestFormat::open_readonly(&output)?;
    let record_ids = compacted
        .scan()
        .map(|event| Ok(event?.block_id))
        .collect::<varlit::Result<Vec<_>>>()?;
    assert_eq!(record_ids, vec![User::ID, User::ID]);
    assert!(!record_ids.contains(&Point::ID));
    assert!(!record_ids.contains(&OP_BLOCK_ID));
    assert!(!record_ids.contains(&TOMBSTONE_BLOCK_ID));

    let users = compacted.keyed_blocks::<User>()?;
    assert_eq!(users.len(), 2);
    assert_eq!(
        opt(|o| users.get(&(20, 82), o))?,
        Some(User {
            fixture_key: 20,
            region: 82,
            name: "after-op".to_string(),
        })
    );
    assert_eq!(opt(|o| users.get(&(21, 82), o))?, None);
    assert_eq!(
        opt(|o| users.get(&(22, 82), o))?,
        Some(User {
            fixture_key: 22,
            region: 82,
            name: "final".to_string(),
        })
    );

    cleanup(&input);
    cleanup(&output);
    Ok(())
}

#[test]
fn compact_keyed_files_materializes_base_and_delta_shards() -> varlit::Result<()> {
    let base = temp_path("compact_base");
    let delta = temp_path("compact_delta");
    let output = temp_path("compact_shards_output");
    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);

    {
        let mut file = TestFormat::create(&base)?;
        file.push(&User {
            fixture_key: 30,
            region: 82,
            name: "base".to_string(),
        })?;
        file.push(&User {
            fixture_key: 31,
            region: 82,
            name: "delete-me".to_string(),
        })?;
        file.flush()?;
    }
    {
        let mut file = TestFormat::create(&delta)?;
        file.push_op::<User>(
            &(30, 82),
            &UserOp {
                rename_to: "delta".to_string(),
            },
        )?;
        file.delete::<User>(&(31, 82))?;
        file.push(&User {
            fixture_key: 32,
            region: 82,
            name: "new".to_string(),
        })?;
        file.flush()?;
    }
    {
        let mut stale = TestFormat::create(&output)?;
        stale.push(&Point { x: 1, y: 1 })?;
        stale.flush()?;
    }

    compact_keyed_files::<User, _>(TestFormat::spec(), &base, &[&delta], &output)?;

    let compacted = TestFormat::open_readonly(&output)?;
    let record_ids = compacted
        .scan()
        .map(|event| Ok(event?.block_id))
        .collect::<varlit::Result<Vec<_>>>()?;
    assert_eq!(record_ids, vec![User::ID, User::ID]);
    assert!(!record_ids.contains(&Point::ID));
    assert!(!record_ids.contains(&OP_BLOCK_ID));
    assert!(!record_ids.contains(&TOMBSTONE_BLOCK_ID));

    let users = compacted.keyed_blocks::<User>()?;
    assert_eq!(users.len(), 2);
    assert_eq!(
        opt(|o| users.get(&(30, 82), o))?,
        Some(User {
            fixture_key: 30,
            region: 82,
            name: "delta".to_string(),
        })
    );
    assert_eq!(opt(|o| users.get(&(31, 82), o))?, None);
    assert_eq!(
        opt(|o| users.get(&(32, 82), o))?,
        Some(User {
            fixture_key: 32,
            region: 82,
            name: "new".to_string(),
        })
    );

    cleanup(&base);
    cleanup(&delta);
    cleanup(&output);
    Ok(())
}

#[test]
fn keyed_materialization_merge_and_compact_share_one_cumulative_budget() -> varlit::Result<()> {
    let base = temp_path("materialized_limit_base");
    let delta = temp_path("materialized_limit_delta");
    let merge_output = temp_path("materialized_limit_merge");
    let compact_output = temp_path("materialized_limit_compact");
    for path in [&base, &delta, &merge_output, &compact_output] {
        cleanup(path);
    }

    {
        let mut file = TestFormat::create(&base)?;
        file.push(&User {
            fixture_key: 1,
            region: 1,
            name: "base materialization".to_string(),
        })?;
        file.flush()?;
    }
    {
        let mut file = TestFormat::create(&delta)?;
        file.push(&User {
            fixture_key: 2,
            region: 1,
            name: "delta materialization".to_string(),
        })?;
        file.flush()?;
    }

    let runtime = ReadLimits::finite_all(u64::MAX).with_max_materialized_bytes(1);
    let limited = TestFormat::spec().tighten_read_limits(runtime);
    assert!(matches!(
        limited
            .open_readonly(&base)?
            .materialized_keyed_blocks::<User>(),
        Err(varlit::Error::LimitExceeded {
            resource: "materialized bytes",
            ..
        })
    ));
    assert!(matches!(
        merge_keyed_files::<User, _>(limited, &base, &[&delta], &merge_output),
        Err(varlit::Error::LimitExceeded {
            resource: "materialized bytes",
            ..
        })
    ));
    assert!(matches!(
        compact_keyed_files::<User, _>(limited, &base, &[&delta], &compact_output),
        Err(varlit::Error::LimitExceeded {
            resource: "materialized bytes",
            ..
        })
    ));
    assert!(!merge_output.exists());
    assert!(!compact_output.exists());

    for path in [&base, &delta, &merge_output, &compact_output] {
        cleanup(path);
    }
    Ok(())
}

#[test]
fn external_merge_spills_and_preserves_shard_ops_deletes_and_atomic_output() -> varlit::Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("base");
    let delta = dir.path().join("delta");
    let output = dir.path().join("output");
    let compact = dir.path().join("compact");
    let mut expected = std::collections::HashMap::new();
    {
        let mut file = TestFormat::create(&base)?;
        for id in 0..300 {
            let value = User {
                fixture_key: id,
                region: 1,
                name: format!("base-{id}"),
            };
            file.push(&value)?;
            expected.insert((id, 1), value);
        }
        file.flush()?;
    }
    {
        let mut file = TestFormat::create(&delta)?;
        for id in (0..300).rev() {
            if id % 3 == 0 {
                file.delete::<User>(&(id, 1))?;
                expected.remove(&(id, 1));
            } else if id % 3 == 1 {
                let name = format!("op-{id}");
                file.push_op::<User>(
                    &(id, 1),
                    &UserOp {
                        rename_to: name.clone(),
                    },
                )?;
                expected.get_mut(&(id, 1)).unwrap().name = name;
            } else {
                let value = User {
                    fixture_key: id,
                    region: 1,
                    name: format!("put-{id}"),
                };
                file.push(&value)?;
                expected.insert((id, 1), value);
            }
        }
        file.flush()?;
    }
    let limited = TestFormat::spec().with_resource_limits(
        ReadLimits::STANDARD
            .with_max_index_bytes(160)
            .with_max_materialized_bytes(512),
    );
    // An owned map genuinely exceeds the result budget; external output does not.
    assert!(
        limited
            .open_readonly(&base)?
            .materialized_keyed_blocks::<User>()
            .is_err()
    );
    merge_keyed_files::<User, _>(limited, &base, &[&delta], &output)?;
    compact_keyed_files::<User, _>(limited, &base, &[&delta], &compact)?;
    for path in [&output, &compact] {
        assert_eq!(
            TestFormat::open_readonly(path)?.materialized_keyed_blocks::<User>()?,
            expected
        );
    }
    let before = std::fs::read(&output)?;
    assert!(matches!(
        varlit::merge_keyed_files_with_key_limit::<User, _>(
            limited,
            &base,
            &[&delta],
            &output,
            299
        ),
        Err(varlit::Error::LimitExceeded {
            resource: "merge distinct keys",
            ..
        })
    ));
    assert_eq!(std::fs::read(&output)?, before);
    Ok(())
}

#[test]
fn merge_and_materialized_reject_block_version_mismatch() -> varlit::Result<()> {
    let base = temp_path("base_v2_payload");
    let output = temp_path("merged_v2_payload");
    cleanup(&base);
    cleanup(&output);

    {
        let mut file = TestFormatV2::create(&base)?;
        file.push(&UserV2 {
            fixture_key: 1,
            region: 82,
            name: "v2".to_string(),
        })?;
        file.flush()?;
    }

    let file = TestFormat::open_readonly(&base)?;
    assert!(matches!(
        file.materialized_keyed_blocks::<User>(),
        Err(varlit::Error::BlockVersionMismatch {
            block_id: 2,
            expected: 1,
            actual: 2
        })
    ));
    assert!(matches!(
        merge_keyed_files::<User, _>(TestFormat::spec(), &base, &[], &output),
        Err(varlit::Error::BlockVersionMismatch {
            block_id: 2,
            expected: 1,
            actual: 2
        })
    ));

    cleanup(&base);
    cleanup(&output);
    Ok(())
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
        .join(format!("varlit_{name}_{}.vrv", std::process::id()));
    TempPath { path, _dir: dir }
}

fn cleanup(path: &PathBuf) {
    let _ = remove_file(path);
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    let _ = remove_file(PathBuf::from(lock));
}

// Test-local adapters over the caller-owned-output read API: the assertions
// around each call keep their old `Option` / value shape.
/// Decodes into a fresh caller-owned value; `None` when the read reports absence.
fn opt<T: varlit::VarlitEmpty>(
    read: impl FnOnce(&mut T) -> varlit::Result<bool>,
) -> varlit::Result<Option<T>> {
    let mut out = T::empty();
    Ok(read(&mut out)?.then_some(out))
}
