// Unit tests of the lock marker and the cache epoch.

// Included by `locks.rs`, whose module it shares.

#[cfg(test)]
mod interrupted_marker_tests {
    use super::*;

    fn classify(bytes: &[u8]) -> Result<bool> {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        Ok(marker_is_interrupted_write(&file))
    }

    #[test]
    fn every_cut_of_a_written_marker_is_recognised_and_nothing_else_is() -> Result<()> {
        assert!(InterruptedMarkerScan::LITERALS[0].starts_with(WRITER_LOCK_MAGIC.as_bytes()));
        for leased in ["", "+"] {
            let marker = format!(
                "{WRITER_LOCK_MAGIC}\npid={leased}4294967295\ncreated_unix_ms=1766000000000\ntarget=/tmp/x\u{e9}y\n"
            );
            let bytes = marker.as_bytes();
            assert!(parse_writer_lock_info(Path::new("m"), &marker).is_ok());
            assert!(!classify(bytes)?, "a complete marker is not cut short");
            for cut in 1..bytes.len() {
                assert!(classify(&bytes[..cut])?, "cut at {cut}");
                let mut zero_filled = bytes[..cut].to_vec();
                zero_filled.resize(bytes.len(), 0);
                assert!(classify(&zero_filled)?, "zero-filled cut at {cut}");
            }
        }
        assert!(classify(&[0; 120])?);
        // The other half of a torn write: zeros where the beginning was,
        // then the rest of the marker exactly as written.
        for leased in ["", "+"] {
            let marker = format!(
                "{WRITER_LOCK_MAGIC}\npid={leased}4294967295\ncreated_unix_ms=1766000000000\ntarget=/tmp/x\u{e9}y\n"
            );
            let bytes = marker.as_bytes();
            for cut in 1..bytes.len() {
                let mut suffix = vec![0; cut];
                suffix.extend_from_slice(&bytes[cut..]);
                assert!(classify(&suffix)?, "suffix from {cut}");
            }
        }
        for foreign in [
            &b"\0not a varlit lock"[..],
            b"\0\0anything\nelse\n",
            b"\0\0pid=1\ntarget=/a\n",
            b"\0\0+=1\ncreated_unix_ms=2\ntarget=/a\n",
            b"\0\0x1\ncreated_unix_ms=2\ntarget=/a\n",
            b"\0\0id=12345678901\ncreated_unix_ms=2\ntarget=/a\n",
            b"\0\0\npid=1\ncreated_unix_ms=\ntarget=/a\n",
            b"\0\0ms=2\ntarget=/a\nextra\n",
            b"\0\0ms=2\ntarget=/a",
            b"\0\0ms=2\0\ntarget=/a\n",
            b"lock-v1\npid=1\ncreated_unix_ms=2\ntarget=/a\n",
        ] {
            assert!(!classify(foreign)?, "{foreign:?}");
        }
        for foreign in [
            &b"not a varlit lock"[..],
            b"varve-lock-v2\npid=1",
            b"varve-lock-v1\npid=x",
            b"varve-lock-v1\npid=\n",
            b"varve-lock-v1\npid=1+",
            b"varve-lock-v1\npid=++1",
            b"varve-lock-v1\npid=12345678901",
            b"varve-lock-v1\npid=1\ntarget=/a\n",
            b"varve-lock-v1\0\npid=1",
            b"varve-lock-v1\npid=1\ncreated_unix_ms=2\ntarget=/a\nextra",
        ] {
            assert!(!classify(foreign)?, "{foreign:?}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod cache_epoch_tests {
    use super::*;

    #[test]
    fn writer_cache_epochs_advance_and_keep_legacy_lock_values() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        let path = Path::new("epoch-fixture.lock");
        let info = WriterLockInfo {
            path: path.into(),
            target_path: PathBuf::from("epoch-fixture"),
            process_id: std::process::id(),
            created_unix_ms: 123,
        };
        let mut last = None;
        for _ in 0..8 {
            let modified = write_writer_lock_info(&mut file, &info)?;
            let parsed = read_writer_lock_info_file(path, &mut file)?.unwrap();
            assert_eq!(parsed.process_id, info.process_id);
            assert_eq!(parsed.created_unix_ms, info.created_unix_ms);
            assert_eq!(parsed.target_path, info.target_path);
            #[cfg(not(miri))]
            {
                let epoch = writer_cache_epoch(&file).expect("test filesystem supports timestamps");
                assert_eq!(modified, Some(epoch.modified));
                if let Some(last) = last {
                    assert!(epoch.modified > last);
                }
                last = Some(epoch.modified);
            }
            #[cfg(miri)]
            {
                let _ = &mut last as &mut Option<SystemTime>;
                assert!(modified.is_none());
            }
            clear_writer_lock_info_at(&mut file, modified)?;
            assert_eq!(file.metadata()?.len(), 0);
            if let Some(modified) = modified {
                assert_eq!(file.metadata()?.modified()?, modified);
            }
        }
        Ok(())
    }
}
