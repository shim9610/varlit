//! The arguments of `commit: transaction_marker(...)` and the settings that
//! need one: an unknown mode, an unknown second argument, a third argument,
//! an unknown commit, and a transaction limit on a format whose commit has
//! no transactions.

use varlit::{VarlitBlock, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "fixed")]
struct Sample {
    value: u64,
}

// A mode that is neither `on_flush` nor `explicit`.
varlit_format! {
    pub struct UnknownMode {
        magic: b"TMA1";
        version: 1;
        endian: little;
        commit: transaction_marker(sometimes);
        blocks: [Sample];
    }
}

// A second argument that is neither `single_barrier` nor `linked`.
varlit_format! {
    pub struct UnknownBarrier {
        magic: b"TMA2";
        version: 1;
        endian: little;
        commit: transaction_marker(explicit, double_barrier);
        blocks: [Sample];
    }
}

// More than a mode and one option.
varlit_format! {
    pub struct ThirdArgument {
        magic: b"TMA3";
        version: 1;
        endian: little;
        commit: transaction_marker(explicit, linked, single_barrier);
        blocks: [Sample];
    }
}

// A commit that is none of the four.
varlit_format! {
    pub struct UnknownCommit {
        magic: b"TMA5";
        version: 1;
        endian: little;
        commit: transaction_log;
        blocks: [Sample];
    }
}

// A transaction limit under a commit that has no transactions.
varlit_format! {
    pub struct LimitWithoutTransactions {
        magic: b"TMA6";
        version: 1;
        endian: little;
        commit: record_footer;
        max_transaction_bytes: 65536;
        blocks: [Sample];
    }
}

// No limit, spelled out, under a commit that has no transactions.
varlit_format! {
    pub struct UnboundedWithoutTransactions {
        magic: b"TMA7";
        version: 1;
        endian: little;
        commit: none;
        max_transaction_bytes: inf;
        blocks: [Sample];
    }
}

// A limit that is neither a byte count nor `inf`.
varlit_format! {
    pub struct UnknownLimitWord {
        magic: b"TMA8";
        version: 1;
        endian: little;
        commit: transaction_marker(explicit);
        max_transaction_bytes: unlimited;
        blocks: [Sample];
    }
}

fn main() {}
