"""Run equivalent workloads in fresh, alternating TS/Rust processes.

Windows memory and CPU counters are read by this parent for both workers. Batch
averages and individually timed calls are kept separate, including timer cost.
"""
import argparse
from contextlib import ExitStack
import ctypes
import datetime
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
from artifact_paths import intermediate_directory
import platform
import queue
import random
import statistics
import shutil
import subprocess
import tempfile
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
CASES = [('clock_only', 0), ('service_read', 0), ('service_call', 0),
         *[(kind, count) for kind in ['event_sync', 'event_async'] for count in [0, 1, 8, 64]],
         ('event_checked', 8),
         *[('query_last', count) for count in [1, 8, 64]],
         *[('waterfall', count) for count in [1, 8, 16, 32, 64]],
         ('plugin_cycle', 0), ('plugin_owned_cycle', 0), ('registration_checked', 0), *[('memory_plugins', count) for count in [0, 100, 1000]],
         ('service_lease', 0), ('service_guarded_call', 0), ('service_guarded_async_call', 0)]
RUST_ONLY = {'service_lease', 'plugin_cycle', 'service_guarded_call', 'service_guarded_async_call'}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def sources():
    paths = [*sorted((ROOT/'crates/cordis/cordis-rs/src').rglob('*.rs')),
             ROOT/'crates/cordis/cordis-rs/examples/performance_compare.rs',
             Path(__file__), ROOT/'scripts/cordis_api_audit/oracle/performance-worker.mjs',
             ROOT/'scripts/cordis_api_audit/oracle/package-lock.json', ROOT/'Cargo.lock',
             ROOT/'Cargo.toml', ROOT/'crates/cordis/cordis-rs/Cargo.toml']
    toolchain = ROOT/'rust-toolchain.toml'
    if toolchain.is_file(): paths.append(toolchain)
    modules = ROOT/'scripts/cordis_api_audit/oracle/node_modules'
    paths += sorted(path for path in modules.rglob('*') if path.is_file() and path.suffix in {'.js', '.mjs', '.cjs', '.json'})
    return {path.relative_to(ROOT).as_posix(): sha(path) for path in paths}


def consistent_memory(read, limit=8):
    observations = []
    for attempt in range(limit):
        sample = dict(read())
        observations.append(sample)
        if sample['peak_rss_bytes'] >= sample['rss_bytes']:
            return sample, observations
        if attempt+1 < limit:
            time.sleep(.001)
    raise ValueError(f'No consistent current/peak memory sample after {limit} reads: {observations}')


def windows_metrics(process):
    from ctypes import wintypes
    class Counters(ctypes.Structure):
        _fields_ = [('cb', wintypes.DWORD), ('faults', wintypes.DWORD),
                   *[(name, ctypes.c_size_t) for name in ['peak_ws', 'working_set', 'peak_pool', 'pool',
                        'peak_nonpaged', 'nonpaged', 'pagefile', 'peak_pagefile', 'private_bytes']]]
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    memory = kernel.K32GetProcessMemoryInfo
    memory.argtypes = [wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
    memory.restype = wintypes.BOOL
    counters = Counters()
    counters.cb = ctypes.sizeof(counters)
    handle = wintypes.HANDLE(int(process._handle))
    def read_memory():
        if not memory(handle, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
        return dict(rss_bytes=counters.working_set, private_bytes=counters.private_bytes,
                    peak_rss_bytes=counters.peak_ws, page_faults=counters.faults)
    selected, observations = consistent_memory(read_memory)
    get_times = kernel.GetProcessTimes
    get_times.argtypes = [wintypes.HANDLE, *[ctypes.POINTER(wintypes.FILETIME)] * 4]
    get_times.restype = wintypes.BOOL
    creation, exit_time, system, user = [wintypes.FILETIME() for _ in range(4)]
    if not get_times(handle, *map(ctypes.byref, [creation, exit_time, system, user])):
        raise ctypes.WinError(ctypes.get_last_error())
    def ns(value): return ((value.dwHighDateTime << 32) | value.dwLowDateTime) * 100
    return dict(integrity_rid=windows_integrity(handle), **selected,
                memory_observations=observations, cpu_ns=ns(system) + ns(user))


def windows_integrity(handle):
    """Record the actual process token, not its elevation flag or parent's label."""
    from ctypes import wintypes
    security = ctypes.WinDLL('advapi32', use_last_error=True)
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    security.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
    security.OpenProcessToken.restype = wintypes.BOOL
    security.GetTokenInformation.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
    security.GetTokenInformation.restype = wintypes.BOOL
    security.GetSidSubAuthorityCount.argtypes = [ctypes.c_void_p]
    security.GetSidSubAuthorityCount.restype = ctypes.POINTER(ctypes.c_ubyte)
    security.GetSidSubAuthority.argtypes = [ctypes.c_void_p, wintypes.DWORD]
    security.GetSidSubAuthority.restype = ctypes.POINTER(wintypes.DWORD)
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    token = wintypes.HANDLE()
    if not security.OpenProcessToken(handle, 8, ctypes.byref(token)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        needed = wintypes.DWORD()
        security.GetTokenInformation(token, 25, None, 0, ctypes.byref(needed))
        if not needed.value: raise ctypes.WinError(ctypes.get_last_error())
        data = ctypes.create_string_buffer(needed.value)
        if not security.GetTokenInformation(token, 25, data, len(data), ctypes.byref(needed)):
            raise ctypes.WinError(ctypes.get_last_error())
        sid = ctypes.cast(data, ctypes.POINTER(ctypes.c_void_p))[0]
        count = security.GetSidSubAuthorityCount(sid)[0]
        if not count: raise ValueError('Token integrity SID has no subauthority')
        return security.GetSidSubAuthority(sid, count - 1)[0]
    finally:
        kernel.CloseHandle(token)


def process_metrics(process):
    if os.name == 'nt':
        return windows_metrics(process)
    if platform.system() == 'Linux':
        directory = Path('/proc')/str(process.pid)
        status = dict(line.split(':', 1) for line in (directory/'status').read_text().splitlines())
        fields = (directory/'stat').read_text().rsplit(')', 1)[1].split()
        private = None
        rollup = directory/'smaps_rollup'
        if rollup.exists():
            private = sum(int(line.split()[1]) * 1024 for line in rollup.read_text().splitlines()
                          if line.startswith(('Private_Clean:', 'Private_Dirty:')))
        return dict(rss_bytes=int(status['VmRSS'].split()[0])*1024, private_bytes=private,
                    peak_rss_bytes=int(status['VmHWM'].split()[0])*1024,
                    cpu_ns=(int(fields[11])+int(fields[12]))*1_000_000_000//os.sysconf('SC_CLK_TCK'))
    raise RuntimeError('Process metrics currently support Windows and Linux only')


def percentile(values, fraction):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(fraction*len(ordered))-1)]


def describe(values):
    return dict(mean=statistics.mean(values), median=statistics.median(values),
                p95=percentile(values, .95), p99=percentile(values, .99), count=len(values))


def bootstrap_ratio(values):
    rng = random.Random(20261125)
    estimates = [statistics.median(rng.choices(values, k=len(values))) for _ in range(5000)]
    return dict(median=statistics.median(values), ci95=[percentile(estimates, .025), percentile(estimates, .975)])


def run_worker(language, case, count, args):
    batch_size = 1 if case in {'plugin_cycle', 'plugin_owned_cycle'} else 128 if count >= 64 else args.batch_size
    parameters = [case, str(count), str(args.batches), str(batch_size), str(args.warmup_ms), str(args.singles)]
    command = ([str(args.rust_exe)] if language == 'rust' else
               [str(args.node_executable), '--expose-gc', str(ROOT/'scripts/cordis_api_audit/oracle/performance-worker.mjs')]) + parameters
    started = time.perf_counter_ns()
    process = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.PIPE, text=True, encoding='utf-8', bufsize=1,
                               env=args.worker_environment)
    messages = queue.Queue()
    errors = []
    def read_output():
        for line in process.stdout:
            messages.put(line)
        messages.put(None)
    def read_errors():
        for line in process.stderr:
            if sum(map(len, errors)) < 65536:
                errors.append(line)
    threading.Thread(target=read_output, daemon=True).start()
    error_reader = threading.Thread(target=read_errors, daemon=True)
    error_reader.start()
    phases = {}
    metrics = {}
    try:
        for expected in ['baseline', 'loaded', 'warmed', 'result', 'cleaned']:
            line = messages.get(timeout=60)
            if line is None:
                process.wait(timeout=5)
                error_reader.join(timeout=1)
                raise RuntimeError(f'{language} {case}:{count} exited {process.returncode}: {"".join(errors)}')
            value = json.loads(line)
            if value.get('phase') != expected:
                raise ValueError(f'Unexpected worker phase: {value.get("phase")} != {expected}')
            if expected == 'baseline':
                startup_ns = time.perf_counter_ns() - started
            phases[expected] = value
            metrics[expected] = process_metrics(process)
            process.stdin.write('go\n')
            process.stdin.flush()
        process.wait(timeout=10)
        if process.returncode:
            error_reader.join(timeout=1)
            raise RuntimeError(f'Worker failed: {"".join(errors)}')
        result = phases['result']
        if language == 'ts':
            assert Path(phases['baseline']['node_executable']).resolve() == args.node_executable
            assert phases['baseline']['node'] == args.node_info['version']
            assert phases['baseline']['arch'] == args.node_info['arch']
        is_memory = case == 'memory_plugins'
        expected_ops = 0 if is_memory else args.batches * batch_size + args.singles
        expected_value = 7 if case in {'service_read', 'service_lease', 'query_last'} else 9 if case in {'service_call', 'service_guarded_call', 'service_guarded_async_call'} else count+1 if case == 'waterfall' else 1
        event = case in {'event_sync', 'event_async', 'event_checked', 'query_last', 'waterfall'}
        assert result['operations'] == expected_ops
        assert result['checksum'] == expected_ops * expected_value
        assert result['callbacks'] == (expected_ops*count if event else 0)
        assert result['checks'] == (expected_ops if case in {'event_checked', 'registration_checked'} else 0)
        assert phases['loaded']['plugins'] == (count+1 if is_memory else 0 if case in {'clock_only', 'plugin_cycle'} else 1)
        assert phases['cleaned']['plugins'] == 0
        if is_memory: assert phases['cleaned']['resource_cleanups'] == count
        for field, length in [('samples_ns_per_op', args.batches), ('single_call_ns', args.singles)]:
            values = result[field]
            assert len(values) == (0 if is_memory else length)
            assert all(isinstance(value, (int, float)) and math.isfinite(value) and value >= 0 for value in values)
        return dict(language=language, case=case, listeners=count, batch_size=batch_size,
                    startup_ns=startup_ns, phases=phases, metrics=metrics)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=10)
        process.stdin.close()
        process.stdout.close()
        process.stderr.close()


def summarize(record):
    result = record['phases']['result']
    small = {key: value for key, value in record.items() if key != 'phases'}
    small.update(setup_ns=record['phases']['loaded']['setup_ns'], cleanup_ns=record['phases']['cleaned']['cleanup_ns'],
                 operations=result['operations'], checksum=result['checksum'], callbacks=result['callbacks'], checks=result['checks'])
    if result['operations']:
        small['batch_average_ns'] = describe(result['samples_ns_per_op'])
        small['single_call_ns'] = describe(result['single_call_ns'])
        small['sequential_ops_per_second'] = 1_000_000_000/small['batch_average_ns']['mean']
    return small


def main(resources):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rounds', type=int, default=10)
    parser.add_argument('--case', action='append', default=[], help='name:listener_count; repeat for a subset')
    parser.add_argument('--batches', type=int, default=41)
    parser.add_argument('--batch-size', type=int, default=1024)
    parser.add_argument('--warmup-ms', type=int, default=300)
    parser.add_argument('--singles', type=int, default=512)
    parser.add_argument('--rust-exe', type=Path)
    parser.add_argument('--normal-host-workers', action='store_true',
                        help='Windows: run a hash-verified Rust executable copy from an ordinary temporary directory; use normal host execution approval')
    parser.add_argument('--output', type=Path, default=ROOT/'tmp/cordis-benchmark/comparison.json')
    parser.add_argument('--skip-build', action='store_true', help='For probe development only; recorded in metadata')
    args = parser.parse_args()
    args.output = intermediate_directory(ROOT, args.output.parent) / args.output.name
    # A user-level preload or JIT flag must not silently change the TS workload.
    args.worker_environment = os.environ.copy()
    for key in ['NODE_OPTIONS', 'NODE_PATH']:
        args.worker_environment.pop(key, None)
    args.node_executable = Path(subprocess.check_output(
        ['node', '-p', 'process.execPath'], env=args.worker_environment, text=True).strip()).resolve()
    args.node_info = json.loads(subprocess.check_output(
        [str(args.node_executable), '-p', 'JSON.stringify({version:process.version,arch:process.arch})'],
        env=args.worker_environment, text=True))
    node_sha = sha(args.node_executable)
    assert not args.rust_exe or args.skip_build, '--rust-exe is only for development probes with --skip-build'
    assert 1 <= args.rounds <= 100
    assert 1 <= args.batches <= 1000 and 1 <= args.batch_size <= 100000
    assert 1 <= args.singles <= 100000 and 0 <= args.warmup_ms <= 10000
    cases = [case for case in CASES if not args.case or f'{case[0]}:{case[1]}' in args.case]
    assert cases and (not args.case or len(set(args.case)) == len(cases)), 'Unknown or duplicate case'
    args.rust_exe = (args.rust_exe or ROOT/'.tools/core-review-target/release/examples'/('performance_compare.exe' if os.name == 'nt' else 'performance_compare')).resolve()
    before = sources()
    if not args.skip_build:
        subprocess.run(['cargo', 'build', '--locked', '--release', '-p', 'cordis-rs', '--example',
                        'performance_compare', '--target-dir', str(ROOT/'.tools/core-review-target')], cwd=ROOT, check=True)
    assert before == sources(), 'Sources changed while building benchmark worker'
    built_executable = args.rust_exe
    if args.normal_host_workers:
        if os.name != 'nt': raise ValueError('--normal-host-workers is for Windows only')
        staging = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix='CodeAgent-Cordis-Benchmark-')))
        staged = staging/args.rust_exe.name
        shutil.copyfile(args.rust_exe, staged)
        assert sha(staged) == sha(args.rust_exe), 'Staged executable hash differs'
        args.rust_exe = staged
    timestamp = datetime.datetime.now(datetime.timezone.utc)
    raw_path = ROOT/'tmp/cordis-benchmark/raw'/f'cordis-comparison-{timestamp:%Y%m%dT%H%M%SZ}-{uuid.uuid4().hex}.jsonl.gz'
    raw_path.parent.mkdir(parents=True, exist_ok=True)
    metadata = dict(started_at=timestamp.isoformat(), source_sha256=before, rust_binary_sha256=sha(args.rust_exe),
                    built_executable=str(built_executable), normal_host_workers=args.normal_host_workers,
                    baseline='@deepseek-ai/cordis@4.0.5', build_profile='release', rust_features='default',
                    build_environment={key: value for key, value in os.environ.items() if key in {'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS'} or key.startswith('CARGO_PROFILE_RELEASE_')},
                    cases=[f'{case}:{count}' for case,count in cases],
                    node=args.node_info['version'], node_arch=args.node_info['arch'],
                    node_executable=str(args.node_executable), node_binary_sha256=node_sha,
                    node_environment_policy='NODE_OPTIONS and NODE_PATH removed from worker environment; explicit --expose-gc only.',
                    rustc=subprocess.check_output(['rustc', '-Vv'], text=True).strip(), platform=platform.platform(),
                    processor=os.environ.get('PROCESSOR_IDENTIFIER', platform.processor()), logical_cpus=os.cpu_count(), python=platform.python_version(),
                    settings={key: getattr(args, key) for key in ['rounds', 'batches', 'batch_size', 'warmup_ms', 'singles', 'skip_build']},
                    memory_policy='TS explicit GC at baseline, loaded and cleaned checkpoints only; no forced collection during timed operations. Rust uses normal allocator.',
                    memory_sampling_policy='Windows: at most 8 API reads, 1ms between inconsistent reads; retain every observation, select the first current<=peak sample, reject persistent inconsistency. Linux: one procfs snapshot.',
                    percentile_policy='single_p50/p95/p99_ns: median of per-process percentiles; single_pooled_call_ns: pooled individual samples across all rounds. Batch averages are separate.',
                    raw_path=raw_path.relative_to(ROOT).as_posix(), limitations=[
                        'Fresh worker processes, warm OS filesystem cache, shared development host; no claim of production throughput.',
                        'Rust callbacks use AtomicU64 and TS callbacks use a JS number; payload overhead is included.',
                        'Single-call samples include timer overhead; batch percentiles are not per-call tail latency.',
                        'Worker/WASI/model/network traffic and multi-thread throughput are not measured.',
                        'service_lease, guarded ServiceRef calls and independent plugin_cycle have different TS lifetime/ownership guarantees, so no TS ratio is reported.',
                        'memory_plugins creates N empty child plugins and one owner in both implementations.'])
    runs = []
    pooled_singles = {}
    integrity_levels = set()
    memory_rereads = 0
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with gzip.open(raw_path, 'xt', encoding='utf-8') as raw:
        for round_index in range(args.rounds):
            # Alternate both implementation order and workload order to reduce drift.
            for case, count in cases if round_index % 2 == 0 else reversed(cases):
                languages = ['rust'] if case in RUST_ONLY else ['ts', 'rust'] if round_index % 2 == 0 else ['rust', 'ts']
                for language in languages:
                    record = run_worker(language, case, count, args)
                    memory_rereads += sum(max(0,len(value.get('memory_observations',[]))-1) for value in record['metrics'].values())
                    record['round'] = round_index
                    if os.name == 'nt':
                        integrity_levels.add(record['metrics']['baseline']['integrity_rid'])
                        assert len(integrity_levels) == 1, 'TS and Rust worker integrity levels differ; use normal host execution with --normal-host-workers'
                    pooled_singles.setdefault((language, case, count), []).extend(record['phases']['result']['single_call_ns'])
                    raw.write(json.dumps(record, separators=(',', ':'))+'\n')
                    raw.flush()
                    runs.append({**summarize(record), 'round': round_index})
                print(f'round {round_index+1}/{args.rounds}: {case}:{count} passed', flush=True)
    assert before == sources(), 'Sources changed during benchmark; discard results'
    assert sha(args.node_executable) == node_sha, 'Node executable changed during benchmark'
    assert sha(args.rust_exe) == metadata['rust_binary_sha256'], 'Rust executable changed during benchmark'
    aggregate = []
    for case, count in cases:
        selected = [run for run in runs if run['case'] == case and run['listeners'] == count]
        row = dict(case=case, listeners=count)
        for language in ['ts', 'rust']:
            group = [run for run in selected if run['language'] == language]
            if not group: continue
            row[language] = dict(startup_ns=statistics.median(run['startup_ns'] for run in group),
                                 setup_ns=statistics.median(run['setup_ns'] for run in group),
                                 cleanup_ns=statistics.median(run['cleanup_ns'] for run in group))
            if case != 'memory_plugins':
                row[language].update(mean_ns_per_op=statistics.median(run['batch_average_ns']['mean'] for run in group),
                                     single_pooled_call_ns=describe(pooled_singles[(language, case, count)]),
                                     single_p50_ns=statistics.median(run['single_call_ns']['median'] for run in group),
                                     single_p95_ns=statistics.median(run['single_call_ns']['p95'] for run in group),
                                     single_p99_ns=statistics.median(run['single_call_ns']['p99'] for run in group),
                                     cpu_ns=statistics.median(run['metrics']['result']['cpu_ns']-run['metrics']['warmed']['cpu_ns'] for run in group))
            row[language]['memory'] = {phase: {field: statistics.median(run['metrics'][phase][field] for run in group)
                                               for field in ['rss_bytes', 'private_bytes', 'peak_rss_bytes']
                                               if all(run['metrics'][phase][field] is not None for run in group)}
                                               for phase in ['baseline', 'loaded', 'cleaned']}
        if case != 'memory_plugins' and case not in RUST_ONLY:
            paired = {language: {run['round']: run for run in selected if run['language'] == language} for language in ['ts', 'rust']}
            row['rust_over_ts'] = bootstrap_ratio([paired['rust'][index]['batch_average_ns']['mean']/paired['ts'][index]['batch_average_ns']['mean'] for index in range(args.rounds)])
        aggregate.append(row)
    metadata['worker_integrity_rids'] = sorted(integrity_levels)
    metadata['memory_api_rereads'] = memory_rereads
    formal = (args.rounds >= 10 and not args.skip_build and cases == CASES
              and args.batches >= 41 and args.batch_size >= 1024 and args.singles >= 512 and args.warmup_ms >= 300
              and (os.name != 'nt' or args.normal_host_workers))
    metadata['formal_policy'] = 'Full case set; >=10 rounds, >=41 batches, >=1024 default batch size, >=512 singles, >=300ms warmup; fresh release build; Windows normal host with matching integrity levels.'
    output = dict(schema_version=2, metadata=metadata, complete=True, formal=formal,
                  finished_at=datetime.datetime.now(datetime.timezone.utc).isoformat(), raw_sha256=sha(raw_path),
                  runs=runs, aggregate=aggregate)
    args.output.write_text(json.dumps(output, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')
    print(f'Wrote {args.output}; {len(runs)} verified fresh processes', flush=True)


if __name__ == '__main__':
    with ExitStack() as resources:
        main(resources)
