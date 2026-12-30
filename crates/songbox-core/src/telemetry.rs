use opentelemetry::metrics::{Counter, Histogram, MeterProvider as _};
use opentelemetry::trace::{Tracer, TracerProvider as _};
use opentelemetry::KeyValue;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::TracerProvider;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrajectoryRecord {
    pub env_id: u64,
    pub step_idx: u64,
    pub action_name: String,
    pub status: i32,
    pub fuel_consumed: u64,
    pub memory_bytes: usize,
    pub latency_us: u64,
    pub trap_kind: Option<String>,
    pub rolled_back: bool,
    pub prune_branch: bool,
    pub prev_state_hash: String,
    pub next_state_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub total_steps: u64,
    pub total_batch_calls: u64,
    pub total_snapshots: u64,
    pub total_forks: u64,
    pub total_rollbacks: u64,
    pub total_verifications: u64,
    pub total_traps: u64,
    pub total_compliance_pruned: u64,
    pub total_fuel_consumed: u64,
    pub max_memory_watermark_bytes: u64,
    pub worker_hot_hits: u64,
    pub worker_hot_misses: u64,
    pub recorded_trajectories: usize,
}

pub struct TelemetryHub {
    _tracer_provider: TracerProvider,
    tracer: opentelemetry_sdk::trace::Tracer,
    _meter_provider: SdkMeterProvider,
    step_counter: Counter<u64>,
    fuel_counter: Counter<u64>,
    trap_counter: Counter<u64>,
    prune_counter: Counter<u64>,
    step_latency_us: Histogram<f64>,
    total_steps: AtomicU64,
    total_batch_calls: AtomicU64,
    total_snapshots: AtomicU64,
    total_forks: AtomicU64,
    total_rollbacks: AtomicU64,
    total_verifications: AtomicU64,
    total_traps: AtomicU64,
    total_compliance_pruned: AtomicU64,
    total_fuel_consumed: AtomicU64,
    max_memory_watermark_bytes: AtomicU64,
    worker_hot_hits: AtomicU64,
    worker_hot_misses: AtomicU64,
    trajectories: Mutex<VecDeque<TrajectoryRecord>>,
    max_trajectory_records: usize,
}

impl TelemetryHub {
    pub fn new(max_trajectory_records: usize) -> Self {
        let tracer_provider = TracerProvider::builder().build();
        let tracer = tracer_provider.tracer("songbox");
        let meter_provider = SdkMeterProvider::builder().build();
        let meter = meter_provider.meter("songbox.runtime");

        let step_counter = meter.u64_counter("songbox.steps.total").build();
        let fuel_counter = meter.u64_counter("songbox.fuel.consumed").build();
        let trap_counter = meter.u64_counter("songbox.traps.total").build();
        let prune_counter = meter.u64_counter("songbox.compliance.pruned_total").build();
        let step_latency_us = meter.f64_histogram("songbox.step.latency_us").build();

        Self {
            _tracer_provider: tracer_provider,
            tracer,
            _meter_provider: meter_provider,
            step_counter,
            fuel_counter,
            trap_counter,
            prune_counter,
            step_latency_us,
            total_steps: AtomicU64::new(0),
            total_batch_calls: AtomicU64::new(0),
            total_snapshots: AtomicU64::new(0),
            total_forks: AtomicU64::new(0),
            total_rollbacks: AtomicU64::new(0),
            total_verifications: AtomicU64::new(0),
            total_traps: AtomicU64::new(0),
            total_compliance_pruned: AtomicU64::new(0),
            total_fuel_consumed: AtomicU64::new(0),
            max_memory_watermark_bytes: AtomicU64::new(0),
            worker_hot_hits: AtomicU64::new(0),
            worker_hot_misses: AtomicU64::new(0),
            trajectories: Mutex::new(VecDeque::with_capacity(max_trajectory_records.min(1024))),
            max_trajectory_records,
        }
    }

    #[inline]
    pub fn record_trajectories_enabled(&self) -> bool {
        self.max_trajectory_records > 0
    }

    /// Lock-free atomic fast-path counters used when per-step trajectory recording is disabled.
    #[inline]
    pub fn record_step_counters(
        &self,
        fuel_consumed: u64,
        memory_bytes: usize,
        is_trap: bool,
        prune_branch: bool,
        rolled_back: bool,
    ) {
        self.total_steps.fetch_add(1, Ordering::Relaxed);
        self.total_fuel_consumed
            .fetch_add(fuel_consumed, Ordering::Relaxed);
        self.max_memory_watermark_bytes
            .fetch_max(memory_bytes as u64, Ordering::Relaxed);
        if is_trap {
            self.total_traps.fetch_add(1, Ordering::Relaxed);
        }
        if prune_branch {
            self.total_compliance_pruned.fetch_add(1, Ordering::Relaxed);
        }
        if rolled_back {
            self.total_rollbacks.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_batch_summary(&self, steps: u64, fuel: u64, traps: u64, pruned: u64) {
        self.step_counter.add(steps, &[]);
        self.fuel_counter.add(fuel, &[]);
        if traps > 0 {
            self.trap_counter.add(traps, &[]);
        }
        if pruned > 0 {
            self.prune_counter.add(pruned, &[]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_batch_all(
        &self,
        steps: u64,
        fuel: u64,
        max_memory_bytes: u64,
        traps: u64,
        pruned: u64,
        rollbacks: u64,
        worker_hits: u64,
        worker_misses: u64,
    ) {
        self.total_steps.fetch_add(steps, Ordering::Relaxed);
        self.total_fuel_consumed.fetch_add(fuel, Ordering::Relaxed);
        self.max_memory_watermark_bytes
            .fetch_max(max_memory_bytes, Ordering::Relaxed);
        if traps > 0 {
            self.total_traps.fetch_add(traps, Ordering::Relaxed);
        }
        if pruned > 0 {
            self.total_compliance_pruned
                .fetch_add(pruned, Ordering::Relaxed);
        }
        if rollbacks > 0 {
            self.total_rollbacks.fetch_add(rollbacks, Ordering::Relaxed);
        }
        if worker_hits > 0 {
            self.worker_hot_hits
                .fetch_add(worker_hits, Ordering::Relaxed);
        }
        if worker_misses > 0 {
            self.worker_hot_misses
                .fetch_add(worker_misses, Ordering::Relaxed);
        }
        self.record_batch_summary(steps, fuel, traps, pruned);
    }

    pub fn record_batch_trajectories(
        &self,
        records: Vec<TrajectoryRecord>,
        worker_hits: u64,
        worker_misses: u64,
    ) {
        if records.is_empty() {
            return;
        }
        let mut fuel = 0u64;
        let mut max_mem = 0u64;
        let mut traps = 0u64;
        let mut pruned = 0u64;
        let mut rollbacks = 0u64;
        for rec in &records {
            fuel += rec.fuel_consumed;
            max_mem = max_mem.max(rec.memory_bytes as u64);
            if rec.trap_kind.is_some() {
                traps += 1;
            }
            if rec.prune_branch {
                pruned += 1;
            }
            if rec.rolled_back {
                rollbacks += 1;
            }
            self.step_latency_us.record(rec.latency_us as f64, &[]);
        }
        self.record_batch_all(
            records.len() as u64,
            fuel,
            max_mem,
            traps,
            pruned,
            rollbacks,
            worker_hits,
            worker_misses,
        );
        if self.max_trajectory_records > 0 {
            let mut guard = self.trajectories.lock();
            let keep = self.max_trajectory_records;
            let skip = records.len().saturating_sub(keep);
            let incoming = records.len() - skip;
            let overflow = guard.len().saturating_add(incoming).saturating_sub(keep);
            for _ in 0..overflow {
                guard.pop_front();
            }
            guard.extend(records.into_iter().skip(skip));
        }
    }

    pub fn record_step(&self, rec: TrajectoryRecord) {
        self.record_step_counters(
            rec.fuel_consumed,
            rec.memory_bytes,
            rec.trap_kind.is_some(),
            rec.prune_branch,
            rec.rolled_back,
        );
        if rec.trap_kind.is_some() {
            self.trap_counter.add(1, &[]);
        }
        if rec.prune_branch {
            self.prune_counter.add(1, &[]);
        }

        // OpenTelemetry instruments & span hook when full trajectory tracing is enabled.
        self.step_counter
            .add(1, &[KeyValue::new("status", rec.status as i64)]);
        self.fuel_counter.add(rec.fuel_consumed, &[]);
        self.step_latency_us.record(rec.latency_us as f64, &[]);
        let _span = self.tracer.in_span("songbox.step", |_| {});

        if self.max_trajectory_records > 0 {
            let mut guard = self.trajectories.lock();
            if guard.len() >= self.max_trajectory_records {
                guard.pop_front();
            }
            guard.push_back(rec);
        }
    }

    pub fn record_batch(&self) {
        self.total_batch_calls.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_snapshot(&self) {
        self.total_snapshots.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_fork(&self, count: u64) {
        self.total_forks.fetch_add(count, Ordering::Relaxed);
    }

    pub fn record_rollback(&self) {
        self.total_rollbacks.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_verify(&self) {
        self.total_verifications.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_trap(&self) {
        self.total_traps.fetch_add(1, Ordering::Relaxed);
        self.trap_counter.add(1, &[]);
    }

    pub fn record_worker_hits_misses(&self, hits: u64, misses: u64) {
        if hits > 0 {
            self.worker_hot_hits.fetch_add(hits, Ordering::Relaxed);
        }
        if misses > 0 {
            self.worker_hot_misses.fetch_add(misses, Ordering::Relaxed);
        }
    }

    pub fn record_verifies(&self, count: u64, hits: u64, misses: u64) {
        if count > 0 {
            self.total_verifications.fetch_add(count, Ordering::Relaxed);
        }
        self.record_worker_hits_misses(hits, misses);
    }

    pub fn record_worker_hit(&self) {
        self.worker_hot_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_worker_miss(&self) {
        self.worker_hot_misses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        TelemetrySnapshot {
            total_steps: self.total_steps.load(Ordering::Relaxed),
            total_batch_calls: self.total_batch_calls.load(Ordering::Relaxed),
            total_snapshots: self.total_snapshots.load(Ordering::Relaxed),
            total_forks: self.total_forks.load(Ordering::Relaxed),
            total_rollbacks: self.total_rollbacks.load(Ordering::Relaxed),
            total_verifications: self.total_verifications.load(Ordering::Relaxed),
            total_traps: self.total_traps.load(Ordering::Relaxed),
            total_compliance_pruned: self.total_compliance_pruned.load(Ordering::Relaxed),
            total_fuel_consumed: self.total_fuel_consumed.load(Ordering::Relaxed),
            max_memory_watermark_bytes: self.max_memory_watermark_bytes.load(Ordering::Relaxed),
            worker_hot_hits: self.worker_hot_hits.load(Ordering::Relaxed),
            worker_hot_misses: self.worker_hot_misses.load(Ordering::Relaxed),
            recorded_trajectories: self.trajectories.lock().len(),
        }
    }

    pub fn drain_trajectories(&self) -> Vec<TrajectoryRecord> {
        self.trajectories.lock().drain(..).collect()
    }

    pub fn export_trajectories_jsonl(&self, path: impl AsRef<Path>) -> std::io::Result<usize> {
        let guard = self.trajectories.lock();
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        for rec in guard.iter() {
            let line = serde_json::to_string(rec)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            writeln!(writer, "{line}")?;
        }
        writer.flush()?;
        Ok(guard.len())
    }
}
