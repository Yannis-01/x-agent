//! 样本存储的序列锁单元：只用原子变量实现单写多读，读取不加锁、不做 I/O，也不需要 `unsafe`。
//! 写者先把版本号加成奇数，写入各个字段，再把版本号加成偶数并发布；读者在读取前后各取一次版本号，
//! 版本号为奇数或前后不一致时重读。

use lightweight_memory_monitor_contracts::{
    HostMemory, LifecycleSample, LifecycleTrigger, MemorySample, SelfMemory,
};
use std::sync::atomic::fence;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// 读者在写入进行中时的最大重试次数；写者只做几十次原子写入，超过它视为读不到。
const MAX_RETRIES: u32 = 64;

const SELF_MEMORY: u32 = 1 << 0;
const RESIDENT_PEAK: u32 = 1 << 1;
const DATA: u32 = 1 << 2;
const FAULTS_MINOR: u32 = 1 << 3;
const FAULTS_MAJOR: u32 = 1 << 4;
const FAULTS_TOTAL: u32 = 1 << 5;
const HOST: u32 = 1 << 6;
const SWAP_TOTAL: u32 = 1 << 7;
const SWAP_FREE: u32 = 1 << 8;
const SESSIONS: u32 = 1 << 9;
const INCOMPLETE: u32 = 1 << 10;

/// 把时刻拆成便于原子存储的秒与纳秒；纪元之前的时刻用负的秒数表示。
fn split(time: SystemTime) -> (i64, u32) {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => (since.as_secs() as i64, since.subsec_nanos()),
        Err(before) => {
            let before = before.duration();
            (
                -i64::try_from(before.as_secs()).unwrap_or(i64::MIN),
                before.subsec_nanos(),
            )
        }
    }
}

/// `split` 的逆运算。
fn join(seconds: i64, nanos: u32) -> SystemTime {
    let part = Duration::new(seconds.unsigned_abs(), nanos);
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH + part
    } else {
        SystemTime::UNIX_EPOCH - part
    }
}

/// 周期样本与边界点样本共用的内存、宿主机与活跃会话数字段，以及各项的存在位。
#[derive(Default)]
struct MemoryFields {
    resident: AtomicU64,
    virtual_size: AtomicU64,
    resident_peak: AtomicU64,
    data: AtomicU64,
    faults_minor: AtomicU64,
    faults_major: AtomicU64,
    faults_total: AtomicU64,
    host_total: AtomicU64,
    host_available: AtomicU64,
    swap_total: AtomicU64,
    swap_free: AtomicU64,
    sessions: AtomicU64,
    present: AtomicU32,
}

impl MemoryFields {
    fn write(&self, memory: Option<&SelfMemory>, host: Option<&HostMemory>, sessions: Option<u64>) {
        let mut present = 0_u32;
        if let Some(memory) = memory {
            self.resident.store(memory.resident, Ordering::Relaxed);
            self.virtual_size
                .store(memory.virtual_size, Ordering::Relaxed);
            present |= SELF_MEMORY;
            for (target, value, flag) in [
                (&self.resident_peak, memory.resident_peak, RESIDENT_PEAK),
                (&self.data, memory.data, DATA),
                (&self.faults_minor, memory.faults_minor, FAULTS_MINOR),
                (&self.faults_major, memory.faults_major, FAULTS_MAJOR),
                (&self.faults_total, memory.faults_total, FAULTS_TOTAL),
            ] {
                if let Some(value) = value {
                    target.store(value, Ordering::Relaxed);
                    present |= flag;
                }
            }
        }
        if let Some(host) = host {
            self.host_total.store(host.total, Ordering::Relaxed);
            self.host_available.store(host.available, Ordering::Relaxed);
            present |= HOST;
            for (target, value, flag) in [
                (&self.swap_total, host.swap_total, SWAP_TOTAL),
                (&self.swap_free, host.swap_free, SWAP_FREE),
            ] {
                if let Some(value) = value {
                    target.store(value, Ordering::Relaxed);
                    present |= flag;
                }
            }
        }
        if let Some(sessions) = sessions {
            self.sessions.store(sessions, Ordering::Relaxed);
            present |= SESSIONS;
        }
        self.present.store(present, Ordering::Relaxed);
    }

    fn has(present: u32, flag: u32) -> bool {
        present & flag == flag
    }

    /// 读取自身进程内存；调用方负责确认读取期间没有写入。
    fn read_memory(&self, present: u32) -> Option<SelfMemory> {
        if !Self::has(present, SELF_MEMORY) {
            return None;
        }
        let optional = |flag, value: &AtomicU64| {
            Self::has(present, flag).then(|| value.load(Ordering::Relaxed))
        };
        Some(SelfMemory {
            resident: self.resident.load(Ordering::Relaxed),
            virtual_size: self.virtual_size.load(Ordering::Relaxed),
            resident_peak: optional(RESIDENT_PEAK, &self.resident_peak),
            data: optional(DATA, &self.data),
            faults_minor: optional(FAULTS_MINOR, &self.faults_minor),
            faults_major: optional(FAULTS_MAJOR, &self.faults_major),
            faults_total: optional(FAULTS_TOTAL, &self.faults_total),
        })
    }

    /// 读取宿主机内存；调用方负责确认读取期间没有写入。
    fn read_host(&self, present: u32) -> Option<HostMemory> {
        if !Self::has(present, HOST) {
            return None;
        }
        Some(HostMemory {
            total: self.host_total.load(Ordering::Relaxed),
            available: self.host_available.load(Ordering::Relaxed),
            swap_total: Self::has(present, SWAP_TOTAL)
                .then(|| self.swap_total.load(Ordering::Relaxed)),
            swap_free: Self::has(present, SWAP_FREE)
                .then(|| self.swap_free.load(Ordering::Relaxed)),
        })
    }

    /// 读取活跃会话数；调用方负责确认读取期间没有写入。
    fn read_sessions(&self, present: u32) -> Option<u64> {
        Self::has(present, SESSIONS).then(|| self.sessions.load(Ordering::Relaxed))
    }
}

/// 把版本号加成奇数，表示写入开始。
fn begin_write(version: &AtomicU64) {
    version.fetch_add(1, Ordering::SeqCst);
}

/// 把版本号加成偶数并发布写入。
fn end_write(version: &AtomicU64) {
    version.fetch_add(1, Ordering::Release);
}

/// 在稳定的版本号之间读取一次；读取期间发生写入时重试，重试超过上限返回空。
fn read_stable<T>(version: &AtomicU64, read: impl Fn() -> T) -> Option<T> {
    for _ in 0..MAX_RETRIES {
        let before = version.load(Ordering::Acquire);
        if before % 2 == 1 {
            continue;
        }
        let value = read();
        fence(Ordering::Acquire);
        if version.load(Ordering::Acquire) == before {
            return Some(value);
        }
    }
    None
}

/// 一份周期样本的序列锁单元；序号为 0 表示还没有样本。
pub(crate) struct SampleCell {
    version: AtomicU64,
    seq: AtomicU64,
    taken_seconds: AtomicI64,
    taken_nanos: AtomicU32,
    fields: MemoryFields,
}

impl SampleCell {
    /// 尚无样本的单元。
    pub(crate) fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            taken_seconds: AtomicI64::new(0),
            taken_nanos: AtomicU32::new(0),
            fields: MemoryFields::default(),
        }
    }

    /// 写入一条周期样本；只允许唯一的写者调用。
    pub(crate) fn write(&self, sample: &MemorySample) {
        let (seconds, nanos) = split(sample.taken_at);
        begin_write(&self.version);
        self.seq.store(sample.seq, Ordering::Relaxed);
        self.taken_seconds.store(seconds, Ordering::Relaxed);
        self.taken_nanos.store(nanos, Ordering::Relaxed);
        self.fields.write(
            sample.self_memory.as_ref(),
            sample.host.as_ref(),
            sample.active_sessions,
        );
        let present = self.fields.present.load(Ordering::Relaxed);
        self.fields.present.store(
            if sample.incomplete {
                present | INCOMPLETE
            } else {
                present & !INCOMPLETE
            },
            Ordering::Relaxed,
        );
        end_write(&self.version);
    }

    /// 读取最新写入的样本；全部字段在同一次版本核对之内读取。
    pub(crate) fn read(&self) -> Option<MemorySample> {
        read_stable(&self.version, || {
            let seq = self.seq.load(Ordering::Relaxed);
            let present = self.fields.present.load(Ordering::Relaxed);
            MemorySample {
                seq,
                taken_at: join(
                    self.taken_seconds.load(Ordering::Relaxed),
                    self.taken_nanos.load(Ordering::Relaxed),
                ),
                self_memory: self.fields.read_memory(present),
                host: self.fields.read_host(present),
                active_sessions: self.fields.read_sessions(present),
                incomplete: MemoryFields::has(present, INCOMPLETE),
            }
        })
        .filter(|sample| sample.seq != 0)
    }
}

const TRIGGER_PRESENT: u32 = 1 << 0;
const UPTIME: u32 = 1 << 1;

/// 四项边界点指标各自的导出进度位；四位齐全才算这个边界点导出完成。
pub(crate) const LIFECYCLE_BYTES_EXPORTED: u32 = 1 << 0;
pub(crate) const LIFECYCLE_SESSIONS_EXPORTED: u32 = 1 << 1;
pub(crate) const LIFECYCLE_FAULTS_EXPORTED: u32 = 1 << 2;
pub(crate) const LIFECYCLE_UPTIME_EXPORTED: u32 = 1 << 3;
const ALL_LIFECYCLE_EXPORTED: u32 = LIFECYCLE_BYTES_EXPORTED
    | LIFECYCLE_SESSIONS_EXPORTED
    | LIFECYCLE_FAULTS_EXPORTED
    | LIFECYCLE_UPTIME_EXPORTED;

/// 一份边界点样本的序列锁单元，另带“待导出”标记。
pub(crate) struct LifecycleCell {
    version: AtomicU64,
    trigger: AtomicU8,
    taken_seconds: AtomicI64,
    taken_nanos: AtomicU32,
    uptime_bits: AtomicU64,
    lifecycle_present: AtomicU32,
    fields: MemoryFields,
    pending: AtomicBool,
    exported: AtomicU32,
}

impl LifecycleCell {
    /// 尚无样本的单元。
    pub(crate) fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            trigger: AtomicU8::new(0),
            taken_seconds: AtomicI64::new(0),
            taken_nanos: AtomicU32::new(0),
            uptime_bits: AtomicU64::new(0),
            lifecycle_present: AtomicU32::new(0),
            fields: MemoryFields::default(),
            pending: AtomicBool::new(false),
            exported: AtomicU32::new(0),
        }
    }

    /// 写入一条边界点样本并标记为待导出；只允许唯一的写者调用。
    pub(crate) fn write(&self, sample: &LifecycleSample) {
        let (seconds, nanos) = split(sample.taken_at);
        begin_write(&self.version);
        self.trigger
            .store(trigger_code(sample.trigger), Ordering::Relaxed);
        self.taken_seconds.store(seconds, Ordering::Relaxed);
        self.taken_nanos.store(nanos, Ordering::Relaxed);
        let uptime = if let Some(seconds) = sample.uptime_seconds {
            self.uptime_bits.store(seconds.to_bits(), Ordering::Relaxed);
            TRIGGER_PRESENT | UPTIME
        } else {
            TRIGGER_PRESENT
        };
        self.lifecycle_present.store(uptime, Ordering::Relaxed);
        self.fields
            .write(sample.self_memory.as_ref(), None, sample.active_sessions);
        end_write(&self.version);
        self.exported.store(0, Ordering::Relaxed);
        self.pending.store(true, Ordering::Release);
    }

    /// 读取最新写入的边界点样本，不改变待导出标记；全部字段在同一次版本核对之内读取。
    pub(crate) fn read(&self) -> Option<LifecycleSample> {
        read_stable(&self.version, || {
            let present = self.fields.present.load(Ordering::Relaxed);
            let lifecycle_present = self.lifecycle_present.load(Ordering::Relaxed);
            (
                lifecycle_present,
                LifecycleSample {
                    trigger: trigger_from(self.trigger.load(Ordering::Relaxed)),
                    taken_at: join(
                        self.taken_seconds.load(Ordering::Relaxed),
                        self.taken_nanos.load(Ordering::Relaxed),
                    ),
                    uptime_seconds: MemoryFields::has(lifecycle_present, UPTIME)
                        .then(|| f64::from_bits(self.uptime_bits.load(Ordering::Relaxed))),
                    self_memory: self.fields.read_memory(present),
                    active_sessions: self.fields.read_sessions(present),
                },
            )
        })
        .filter(|(lifecycle_present, _)| MemoryFields::has(*lifecycle_present, TRIGGER_PRESENT))
        .map(|(_, sample)| sample)
    }

    /// 该边界点是否等待导出。
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// 清掉待导出标记；返回调用者是否是清除它的人。
    pub(crate) fn clear_pending(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    /// 记录一项边界点指标已导出；返回这个边界点的四项指标是否已经全部导出。
    pub(crate) fn mark_exported(&self, metric: u32) -> bool {
        let exported = self.exported.fetch_or(metric, Ordering::AcqRel) | metric;
        exported == ALL_LIFECYCLE_EXPORTED
    }
}

fn trigger_code(trigger: LifecycleTrigger) -> u8 {
    match trigger {
        LifecycleTrigger::Startup => 0,
        LifecycleTrigger::Shutdown => 1,
    }
}

fn trigger_from(code: u8) -> LifecycleTrigger {
    match code {
        1 => LifecycleTrigger::Shutdown,
        _ => LifecycleTrigger::Startup,
    }
}
