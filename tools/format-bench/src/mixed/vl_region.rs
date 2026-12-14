//! Varlit log in a shared log region (#154): the same three blocks, in a
//! format whose log is published through a ring. The format declares keyed
//! storage with no keyed block, which is how a log-only format gets a ring
//! today; a region has no transaction markers, so `sync()` makes a window
//! visible and durable at once. `FB_REGION_RING=<bytes>` sets the ring
//! (2 MiB, keyed storage's default, otherwise). Readers follow and walk
//! forward from where they stopped, as the native candidates do.
//! app-built: nothing
use super::*;
use varlit::VarlitEmpty;
use varlit::{VarlitBlock, VarlitFile, varlit_format};
use vl::{ABlock as VA, BBlock as VB, CBlock as VC};
type Outs = (VA, VB, VC);

varlit_format! {
    pub struct MixedRegion {
        magic: b"MIXEDRGN";
        version: 1;
        limits {
            record_payload: 67_108_864;
            logical_payload: 268_435_456;
            materialized_bytes: 1_073_741_824;
        }
        endian: little;
        schema_hash: computed;
        integrity: crc32_with_header;
        keyed_storage: in_place;
        log_storage: region;
        blocks: [VA, VB, VC];
    }
}

pub fn region_spec() -> varlit::FormatSpec {
    let spec = MixedRegion::spec();
    match std::env::var("FB_REGION_RING")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        Some(bytes) => spec.with_ring_bytes(bytes),
        None => spec,
    }
}

pub struct W(VarlitFile);
pub fn create(p: &Path) -> Result<Box<dyn AcqWriter>> {
    let mut f = VarlitFile::create(vl_write(region_spec()), p)?;
    f.sync()?;
    Ok(Box::new(W(f)))
}
impl AcqWriter for W {
    fn append(&mut self, a: BA, b: BB, c: BC) -> Result<()> {
        let (a, b, c) = (&a, &b, &c);
        let (xa, xb, xc) = (vl::to_a(a), vl::to_b(b), vl::to_c(c));
        self.0.push_info(&xa)?;
        self.0.push_info(&xb)?;
        self.0.push_info(&xc)?;
        Ok(())
    }
    /// A region publishes at `sync` only, which is also durable.
    fn publish(&mut self, _durable: bool) -> Result<()> {
        self.0.sync()?;
        Ok(())
    }
}
pub struct R {
    f: VarlitFile,
    want: [bool; 3],
    fwd: vl_native::Fwd,
    scratch: Vec<u8>,
    outs: Outs,
}
pub fn open(p: &Path, want: [bool; 3]) -> Result<Box<dyn AcqReader>> {
    Ok(Box::new(R {
        f: VarlitFile::open_readonly(vl_spec(region_spec()), p)?,
        want,
        fwd: vl_native::Fwd::new(),
        scratch: Vec::new(),
        outs: Outs::empty(),
    }))
}
impl AcqReader for R {
    fn poll(&mut self, s: &mut Sink) -> Result<bool> {
        let (want, scratch, outs) = (self.want, &mut self.scratch, &mut self.outs);
        self.fwd.poll(&mut self.f, |f, e| {
            if e.block_id() == VA::ID && want[0] {
                f.decode_block_into(e, scratch, &mut outs.0)?;
                vl::sink_a(s, &outs.0);
            } else if e.block_id() == VB::ID && want[1] {
                f.decode_block_into(e, scratch, &mut outs.1)?;
                vl::sink_b(s, &outs.1);
            } else if e.block_id() == VC::ID && want[2] {
                f.decode_block_into(e, scratch, &mut outs.2)?;
                vl::sink_c(s, &outs.2);
            }
            Ok(())
        })
    }
}
