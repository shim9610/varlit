use varlit::varlit_format;

// Experimental: a format declares that its log goes into a shared region.
// The declaration reaches the spec and the schema hash. This format has keyed
// storage and no matrix block: the region is published through keyed
// storage's ring, and its area is the end of the keyed storage metadata
// record.
varlit_format! {
    pub format Regional {
        magic: b"REGIONAL";
        version: 1;
        schema_hash: computed;
        keyed_storage: in_place;
        log_storage: region;
        blocks {
            variable Entry(id = 1, key = [id]) { id: u64 }
            fixed Event(id = 2) { at: u64 }
        }
    }
}

// `linear` restates the default.
varlit_format! {
    pub format Linear {
        magic: b"LINEARLG";
        version: 1;
        log_storage: linear;
        blocks {
            fixed Tick(id = 1) { at: u64 }
        }
    }
}

fn main() {
    let spec = Regional::spec();
    assert_eq!(spec.log_storage(), varlit::LogStorage::Region);
    assert_eq!(spec.schema_hash(), spec.computed_schema_hash());
    spec.validate().expect("keyed storage gives the region its ring");
    assert_eq!(Linear::spec().log_storage(), varlit::LogStorage::Linear);
    Linear::spec().validate().expect("the append log is the default");
}
