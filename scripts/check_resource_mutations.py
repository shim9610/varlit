#!/usr/bin/env python3
"""Run exact production helper bodies against deliberately broken variants."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import tempfile
from check_publication_protocol import detected
from check_proof_contracts import MANIFEST, validate

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / 'crates/varlit-core/src'


def baseline_harnesses(manifest):
    """Rebase registered production proofs onto the extracted scratch modules."""
    registered = [h for contract in manifest['contracts'] for h in contract['harnesses']]
    prefixes = [
        ('file::resident_index::uniform_prefix_proofs::', 'uniform::uniform_prefix_proofs::'),
        ('compression_buffers::resource_steps::proofs::', 'compression_steps::proofs::'),
        ('compression_buffers::resource_steps::contract_proofs::', 'compression_steps::contract_proofs::'),
        ('scratch_index::tree::contract_proofs::', 'tree::contract_proofs::'),
        ('chunks::contract_proofs::', 'chunks::contract_proofs::'),
        ('spill_file::proofs::', 'spill_file::proofs::'),
        ('scratch_index::tree::resource_proofs::', 'tree::resource_proofs::'),
        ('codec::resource_proofs::', 'decoder::resource_proofs::'),
        ('decode_state::proofs::', 'decode_state::proofs::'),
    ]
    expected = []
    for production, scratch in prefixes:
        matches = [scratch + h[len(production):] for h in registered if h.startswith(production)]
        if not matches:
            raise ValueError('missing resource proof family: ' + production)
        expected.extend(matches)
    # The chunk fixture extracts only this production helper and its proof.
    chunk = 'chunks::resource_proofs::full_width_chunk_table_bounds_iteration_by_real_input'
    if registered.count(chunk) != 1:
        raise ValueError('missing or duplicate chunk-table proof')
    expected.append(chunk.replace('::resource_proofs::', '::proofs::'))
    if len(expected) != len(set(expected)):
        raise ValueError('duplicate resource proof contract')
    consumer = 'chunks::resource_proofs::incomplete_chunk_table_rejects_before_entry_read_or_allocation'
    if registered.count(consumer) != 1:
        raise ValueError('missing/duplicate composed chunk consumer')
    expected.append(consumer)
    return expected


def function(source, name):
    start = source.index('fn ' + name + '(')
    fn_start = start
    prefix = source.rfind('\n\n', 0, start) + 2
    attribute = source.find('#[', prefix, start)
    if attribute != -1:
        start = attribute  # Keep the actual cfg/contract attributes, not a second model.
    if start == fn_start:
        start = source.rfind('\n', 0, fn_start) + 1  # Keep unsafe/visibility modifiers.
    opening = source.index('{', fn_start)
    depth = 1
    end = opening + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]



def module_text(path):
    """`path`'s text with every top-level `include!("...");` line replaced by
    the included file, recursively: a module split across included files is
    read as one source, in the order the compiler sees it."""
    lines = []
    for line in Path(path).read_text().splitlines(keepends=True):
        match = re.fullmatch(r'include!\("([^"]+)"\);\n?', line)
        if match:
            lines.append(module_text(Path(path).parent / match.group(1)))
        else:
            lines.append(line)
    return ''.join(lines)


def decoder_fixture():
    source = module_text(SRC/'codec.rs')
    def body(name):
        start = re.search(r'fn ' + name + r'[(<]', source).start()
        opening = source.index('{', start); depth = 1; end = opening + 1
        while depth:
            depth += (source[end] == '{') - (source[end] == '}'); end += 1
        return source[start:end]
    start = source.index('pub struct Decoder<')
    structure = source[start:source.index("impl<'a> Decoder", start)]
    # Keyed storage's callback names the crate's keyed block trait, which
    # this fixture does not carry; no proof here decodes through it.
    keyed = structure.find('struct KeyedCallback')
    if keyed != -1:
        structure = structure[:keyed] + structure[structure.index('struct CallbackGuard', keyed):]
    methods = ['new', 'new_limited', 'decode_from_slice_accounted', 'remaining',
               'decode_nested', 'charge_materialization', 'decode_complete',
               'decode_value','with_callback','with_existing_callback',
               'read_exact', 'read_u8', 'read_u64', 'read_len',
               'read_positional_frame', 'preflight_count',
               'screen_map_wire_length', 'preflight_hash_map_count']
    # new/new_limited also name Encoder methods: search only the Decoder impl.
    encoder_end = source.index("impl<'a> Decoder")
    prefix = source[:encoder_end]; source = source[encoder_end:]
    methods_text = '\n'.join(body(name) for name in methods)
    source = prefix + source
    wire_start = source.index('pub enum WireType')
    wire = source[wire_start:source.index('impl WireType', wire_start)]
    rule_start = source.index('std::thread_local! {')
    opening = source.index('{', rule_start); depth = 1; rule_end = opening + 1
    while depth:
        depth += (source[rule_end] == '{') - (source[rule_end] == '}'); rule_end += 1
    rule = source[rule_start:rule_end] + '\n'
    standard = re.search(r'const STANDARD_MATERIALIZATION_LIMIT:[^;]+;', source).group()
    group = re.search(r'const HASH_TABLE_GROUP_BYTES:[^;]+;', source).group() + re.search(r'const MAP_PREALLOCATION_ENTRIES:[^;]+;', source).group()
    return ("use std::collections::HashSet; use std::mem::{size_of,align_of};\n"
            "#[derive(Clone, Copy, PartialEq, Eq)] enum Endian { Little, Big }\n"
            "enum Error { UnexpectedEof, InvalidUtf8, TrailingBytes { remaining: usize }, LengthOverflow { value: u64 },"
            "InvalidCanonicalEncoding(&'static str), ResourceArithmeticOverflow { resource: &'static str },"
            "LimitExceeded { resource: &'static str, actual: u64, limit: u64 } }\n"
            "type Result<T> = std::result::Result<T,Error>;\n" + wire + structure +
            "struct BuiltinCodec<T> { invariant: std::marker::PhantomData<fn(T)->T>, callback_free: bool }\n"
            "trait VarlitDecode: Sized { const __VARLIT_BUILTIN:Option<BuiltinCodec<Self>>=None; const WIRE_TYPE: WireType; const __VARLIT_UNDELIMITED: bool = false; fn decode_varlit(d: &mut Decoder<'_>) -> Result<Self>; fn decode_array<const N:usize>(_:&mut Decoder<'_>)->Result<[Self;N]>{ panic!(\"array callback outside extracted resource scope\") } fn decode_varlit_into(_:&mut Self,_:&mut Decoder<'_>)->Result<()>{ panic!(\"in-place callback outside extracted resource scope\") } }\n"
            "impl VarlitDecode for () { const WIRE_TYPE: WireType = WireType::Unit; fn decode_varlit(_: &mut Decoder<'_>) -> Result<Self> { Ok(()) } }\n"
            "impl<'a> Decoder<'a> {" + standard + methods_text + "}\n" + group +
            body('minimum_wire_size') + body('hash_table_reservation_bytes') + body('hash_map_decode_reservation_bytes') +
            # The positional slot rule: its thread-local, reader and decode.
            rule + body('legacy_positional_rule') + body('decode_positional') +
            '\n#[cfg(kani)] #[path="verification/decoder.rs"] mod resource_proofs;\n')


def bindings():
    checks = [('compression_buffers.rs', 'resource_steps::output_capacity(', 1),
              ('compression_buffers.rs', 'resource_steps::block_extent(', 1),
              ('compression_buffers.rs', 'resource_steps::stream_progress(', 1),
              ('spill_file.rs', 'limited_write_all(&mut self.position', 1),
              ('scratch_index/tree.rs', 'take_visit(remaining)', 1),
              ('scratch_index/tree.rs', '!height_matches(', 2),
              ('chunks.rs', 'table_extent(header.chunk_count as usize, encoded.len())', 1)]
    for path, text, count in checks:
        if module_text(SRC/path).count(text) != count:
            raise ValueError(f'production binding missing or ambiguous: {path}: {text}')
    return checks


MUTATIONS = [
    ('decoder-charge-omitted', 'decoder.rs', 'self.materialization_remaining = next;', 'let _ = next;',
     'full_width_decoder_charge_preserves_budget_on_failure', 'failed decoder charge replenished or consumed budget'),
    ('zero-width-charge-omitted', 'decoder.rs', 'materialized_entry_bytes.max(1)', 'materialized_entry_bytes',
     'full_width_collection_preflight_bounds_zero_width_work', 'if accepted { budget - charge as u64 } else { budget }'),
    ('nested-error-refunds-charge', 'decoder.rs', 'self.materialization_remaining = nested.materialization_remaining;', 'let _ = nested.materialization_remaining;',
     'nested_failure_cannot_refund_a_successful_charge', 'nested error refunded charge'),
    ('accounted-error-refunds-charge', 'decoder.rs', '*materialization_remaining = decoder.materialization_remaining;', 'let _ = decoder.materialization_remaining;',
     'retained_sibling_decodes_share_one_budget_even_after_errors', 'accounted decode reset the shared budget'),
    ('hashmap-overlap-omitted', 'decoder.rs', '?.checked_mul(copies)', '?.checked_mul(1)',
     'hashmap_preflight_accounts_for_overlapping_tables', 'rehash overlap is not charged'),
    ('positional-frame-truncated', 'decoder.rs', 'let len = self.read_len()?;\n        self.read_exact(len)',
     'let len = self.read_len()?;\n        self.read_exact(len.min(self.remaining()))',
     'positional_frame_takes_exactly_its_declared_bytes_or_fails', 'positional frame accepted a payload past its input'),
    ('positional-decode-reads-parent', 'decoder.rs', 'let bytes = decoder.read_positional_frame()?;\n    decoder.decode_nested::<T>(bytes)',
     'decoder.read_len()?;\n    decoder.decode_value::<T>()',
     'positional_undelimited_decode_stays_inside_its_frame', 'positional decode left its frame end'),
    ('legacy-positional-rule-ignored', 'decoder.rs', 'if !T::__VARLIT_UNDELIMITED || legacy_positional_rule() {\n        return decoder.decode_value::<T>();',
     'if !T::__VARLIT_UNDELIMITED {\n        return decoder.decode_value::<T>();',
     'legacy_positional_decode_is_decode_value', 'legacy positional outcome differs'),
    ('stream-output-bound-omitted', 'compression_steps.rs', '&& next <= expected', '',
     'streaming_step_is_bounded_and_strictly_progresses', 'compression_steps::stream_progress::'),
    ('stream-stall-accepted', 'compression_steps.rs', 'next <= expected && (after > before || written != 0)', 'next <= expected',
     'streaming_step_is_bounded_and_strictly_progresses', 'compression_steps::stream_progress::'),
    ('output-ignores-blocks', 'compression_steps.rs', 'actual > bound || ', '',
     'output_requests_respect_both_limits', 'compression_steps::output_capacity::'),
    ('output-rejects-valid', 'compression_steps.rs', 'Some(actual) => Some(usize::try_from(actual).unwrap_or(maximum))', 'Some(_actual) => None',
     'output_requests_respect_both_limits', 'compression_steps::output_capacity::'),
    ('block-does-not-progress', 'compression_steps.rs', 'offset.checked_add(3)?', 'offset.checked_add(0)?',
     'arbitrary_block_step_progresses_or_rejects', 'compression_steps::block_extent::'),
    ('block-size-cap-omitted', 'compression_steps.rs', 'if size > 128 * 1024 {', 'if false {',
     'arbitrary_block_step_progresses_or_rejects', 'compression_steps::block_extent::'),
    ('chunk-table-limit-omitted', 'chunks.rs', '(end <= input_len)', '(true)',
     'full_width_chunk_table_bounds_iteration_by_real_input', 'chunks::table_extent::'),
    ('child-height-not-checked', 'tree.rs', '    expected.is_none_or(|height| height == actual)\n}', '    true\n}',
     'accepted_child_height_strictly_decreases', 'tree::height_matches::'),
    ('prefix-truncation-count-lost', 'uniform.rs', 'self.count = count;', 'let _ = count;',
     'full_width_bounded_prefix_truncation_only_removes_rows', 'assertion failed: p.count == count.min'),
    ('visit-fuel-not-consumed', 'tree.rs', '*remaining = remaining.checked_sub(1)?;', 'let _ = remaining.checked_sub(1)?;',
     'every_node_visit_consumes_finite_fuel', 'tree::take_visit::'),
    ('spill-cap-bypassed', 'spill_file.rs', 'check_extent(Some(maximum), end)?;', 'let _ = (maximum, end);',
     'limited_writes_preserve_progress_across_failure_and_retry', 'over-limit write reached backend'),
    ('spill-partial-progress-lost', 'spill_file.rs', '*position += n as u64;', 'let _ = n;',
     'limited_writes_preserve_progress_across_failure_and_retry', 'partial write position lost'),
]



def chunk_fixture():
    source=(SRC/'chunks.rs').read_text()
    proofs=(SRC/'verification/chunks.rs').read_text()
    def structure(name):
        start=source.index('struct '+name+' {');end=source.index('}',start)+1
        return source[start:end]
    parts=['const CHUNK_ENTRY_LEN:usize=16;const CHUNKED_HEADER_LEN:usize=32;',
           'const CHUNKED_MAGIC:&[u8;4]=b"VCHK";const CHUNKED_VERSION:u16=1;const ALGORITHM_ZSTD:u8=1;',
           '#[derive(Debug)] enum Error {InvalidChunkedBytes,InvalidCompressionHeader}',
           'type Result<T>=std::result::Result<T,Error>;',
           structure('ChunkedHeader'),structure('ChunkEntry')]
    parts.extend(function(source,name) for name in ['table_extent','parse_header','parse_entry','validate_chunked_bytes'])
    parts.append('pub(crate) mod compression_buffers { use super::*; pub fn validate_frame_output_len(_: &[u8],_:u64)->Result<bool> { assert!(false,"frame backend outside structural contract"); Err(Error::InvalidChunkedBytes) } }\n')
    parts.append('#[cfg(kani)] mod proofs {use super::*;\n'+function(proofs,'full_width_chunk_table_bounds_iteration_by_real_input')+'\n}')
    parts.append('#[cfg(kani)] #[path="verification/chunk_contracts.rs"] mod contract_proofs;')
    parts.append('#[cfg(kani)] mod resource_proofs {use super::*;\n'+
        '\n'.join(function(proofs,name) for name in ['forbidden_entry_read','forbidden_allocation','incomplete_chunk_table_rejects_before_entry_read_or_allocation'])+'\n}')
    return '\n'.join(parts)


MUTATIONS += [
    ('table-contract-detects-real-body-error','chunks.rs','(end <= input_len).then_some(end)','Some(end)',
     'table_extent_contract_is_total_and_exact','chunks::table_extent::'),
    ('weakened-contract-breaks-consumer','chunks.rs','Some(actual) => *actual as u128 == end && end <= input_len as u128,','Some(_actual) => true,',
     'incomplete_chunk_table_rejects_before_entry_read_or_allocation','incomplete chunk table reached an entry read'),
    ('consumer-ignores-table-rejection','chunks.rs','let entries_end = table_extent(header.chunk_count as usize, encoded.len())\n        .ok_or(Error::InvalidChunkedBytes)?;',
     'let entries_end = table_extent(header.chunk_count as usize, encoded.len()).unwrap_or(48);',
     'incomplete_chunk_table_rejects_before_entry_read_or_allocation','incomplete chunk table reached an entry read'),
    ('consumer-allocates-before-admission','chunks.rs','let header = parse_header(encoded)?;',
     'let _unwanted = unsafe { std::alloc::alloc(std::alloc::Layout::new::<u8>()) };\n    let header = parse_header(encoded)?;',
     'incomplete_chunk_table_rejects_before_entry_read_or_allocation','structural chunk admission allocated'),
    ('fuel-writes-outside-frame','tree.rs','*remaining = remaining.checked_sub(1)?;',
     'unsafe { CONTRACT_WITNESS = true; }\n    *remaining = remaining.checked_sub(1)?;',
     'fuel_contract_preserves_failure_and_decreases_success','assignable'),
]

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--output', type=Path, required=True)
    args = p.parse_args()
    out = args.output.resolve(); out.mkdir(parents=True, exist_ok=True)
    report = dict(bindings=bindings(), mutations=[], sources={})
    expected = baseline_harnesses(json.loads(MANIFEST.read_text()))
    spill = (SRC/'spill_file.rs').read_text()
    directory = (SRC/'native_directory.rs').read_text()
    prefix_start = directory.rfind('#[derive(Debug)]', 0, directory.index('pub(super) struct UniformPrefix'))
    prefix = directory[prefix_start:directory.index('fn invalid_boundary()',prefix_start)]
    originals = {
        'decoder.rs': decoder_fixture(),
        'decode_state.rs': (SRC/'decode_state.rs').read_text(),
        'compression_steps.rs': (SRC/'compression_steps.rs').read_text(),
        'spill_file.rs': 'use std::io;\n'+function(spill,'check_extent')+'\n'+function(spill,'limited_write_all')+'\n#[cfg(kani)]\n#[path="verification/spill.rs"]\nmod proofs;\n',
        'uniform.rs': prefix,
        'chunks.rs': chunk_fixture(),
        'tree.rs': 'static mut CONTRACT_WITNESS:bool=false;\n'+function((SRC/'scratch_index/tree.rs').read_text(),'height_matches')+'\n'+function((SRC/'scratch_index/tree.rs').read_text(),'take_visit')+'\n#[cfg(kani)]\n#[path="verification/traversal.rs"]\nmod resource_proofs;\n#[cfg(kani)]\n#[path="verification/traversal_contracts.rs"]\nmod contract_proofs;\n',
    }
    # Only the named full production bodies are extracted; no algorithm model.
    report['sources'] = {k: hashlib.sha256(v.encode()).hexdigest() for k,v in originals.items()}
    env = {**os.environ, 'CARGO_TARGET_DIR': str(ROOT/'target/resource-mutation-build')}
    with tempfile.TemporaryDirectory(prefix='varlit-resource-proofs-') as tmp:
        crate = Path(tmp); (crate/'src/verification').mkdir(parents=True)
        (crate/'Cargo.toml').write_text('[package]\nname="resource-negative-controls"\nversion="0.0.0"\nedition="2024"\n[workspace]\n[lints.rust]\nunexpected_cfgs={level="warn",check-cfg=["cfg(kani)"]}\n')
        (crate/'src/lib.rs').write_text('mod compression_steps;\nmod spill_file;\nmod tree;\nmod chunks;\nmod compression_buffers {pub(crate) use crate::chunks::compression_buffers::validate_frame_output_len;}\nmod uniform;\nmod decoder;\nmod decode_state;\n')
        for path, content in originals.items(): (crate/'src'/path).write_text(content)
        for name in ['compression','spill','traversal','uniform_prefix','decoder','chunk_contracts','compression_contracts','traversal_contracts','decode_transitions']:
            (crate/f'src/verification/{name}.rs').write_bytes((SRC/f'verification/{name}.rs').read_bytes())
        cmd = ['cargo','kani','--manifest-path',str(crate/'Cargo.toml'),'--default-unwind','5','-Z','function-contracts','-Z','stubbing']
        def run(name, command):
            with (out/(name+'.log')).open('w') as log:
                code = subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT, timeout=300).returncode
            return code, (out/(name+'.log')).read_text()
        # Match the full-crate suite's two workers within the existing runner
        # budget. Each deliberately mutated fixture remains sequential below.
        code, log = run('baseline',cmd+['--jobs','2','--output-format','terse'])
        if code:
            raise RuntimeError('unmodified resource proofs failed')
        report['baseline_harnesses'] = validate(log, expected)
        for name,path,before,after,harness,assertion in MUTATIONS:
            original = originals[path]
            if original.count(before) != 1: raise ValueError('stale mutation '+name)
            target = crate/'src'/path; target.write_text(original.replace(before,after,1))
            code, log = run(name,cmd+['--harness',harness])
            target.write_text(original)
            killed = detected(log,code,assertion)
            report['mutations'].append(dict(name=name,harness=harness,expected_assertion=assertion,detected=killed,exit_code=code))
            (out/'summary.json').write_text(json.dumps(report,indent=2)+'\n')
            print(f'RESOURCE_MUTATION {name}: {killed}',flush=True)
            if not killed: raise RuntimeError('negative control not detected: '+name)
    print(f'RESOURCE_MUTATIONS {len(MUTATIONS)}/{len(MUTATIONS)} detected')

if __name__ == '__main__': main()
