package songbox

/*
#cgo CFLAGS: -I../../crates/songbox-ffi/include
#cgo LDFLAGS: -L../../target/release -lsongbox_ffi -Wl,-rpath,${SRCDIR}/../../target/release
#include <stdlib.h>
#include "songbox.h"
*/
import "C"

import (
	"encoding/json"
	"errors"
	"fmt"
	"unsafe"
)

// PoolConfig configures a SongBox Wasm SandboxPool via the Rust C-ABI engine.
type PoolConfig struct {
	WasmPath               string `json:"wasm_path"`
	CacheDir               string `json:"cache_dir,omitempty"`
	NumWorkers             int    `json:"num_workers,omitempty"`
	MaxMemoryBytes         int    `json:"max_memory_bytes,omitempty"`
	DefaultFuelBudget      uint64 `json:"default_fuel_budget,omitempty"`
	DefaultEpochDeadlineMs uint64 `json:"default_epoch_deadline_ms,omitempty"`
	BaseClockMs            uint64 `json:"base_clock_ms,omitempty"`
	ClockStepDeltaMs       uint64 `json:"clock_step_delta_ms,omitempty"`
	EagerStateHash         bool   `json:"eager_state_hash,omitempty"`
}

// StepOutcome captures the result, telemetry, and state hashes of one Wasm transition.
type StepOutcome struct {
	EnvID         uint64  `json:"env_id"`
	Status        int     `json:"status"`
	ResponseJSON  string  `json:"response_json"`
	PruneBranch   bool    `json:"prune_branch"`
	FuelConsumed  uint64  `json:"fuel_consumed"`
	MemoryBytes   int     `json:"memory_bytes"`
	LatencyUs     uint64  `json:"latency_us"`
	TrapKind      *string `json:"trap_kind"`
	RolledBack    bool    `json:"rolled_back"`
	StateHashHex  string  `json:"state_hash_hex"`
	MemoryHashHex string  `json:"memory_hash_hex"`
}

// EvalOutcome captures the co-located guest_verify report and latency.
type EvalOutcome struct {
	EnvID        uint64 `json:"env_id"`
	Status       int    `json:"status"`
	ReportJSON   string `json:"report_json"`
	FuelConsumed uint64 `json:"fuel_consumed"`
	LatencyUs    uint64 `json:"latency_us"`
	StateHashHex string `json:"state_hash_hex"`
}

// SnapshotStats reports adaptive CoW memory deduplication metrics for one snapshot.
type SnapshotStats struct {
	LogicalBytes int  `json:"logical_bytes"`
	StoredBytes  int  `json:"stored_bytes"`
	ReusedPages  int  `json:"reused_pages"`
	IsCowTier    bool `json:"is_cow_tier"`
}

// Pool wraps a native Rust + Wasmtime SandboxPool handle.
type Pool struct {
	ptr *C.SongBoxPool
}

func takeCString(cs *C.char) string {
	if cs == nil {
		return ""
	}
	defer C.songbox_string_free(cs)
	return C.GoString(cs)
}

func lastError() error {
	cs := C.songbox_last_error()
	if cs == nil {
		return errors.New("songbox: unknown native error")
	}
	return errors.New(takeCString(cs))
}

// NewPool creates a new SandboxPool instance.
func NewPool(cfg PoolConfig) (*Pool, error) {
	b, err := json.Marshal(cfg)
	if err != nil {
		return nil, err
	}
	cs := C.CString(string(b))
	defer C.free(unsafe.Pointer(cs))
	ptr := C.songbox_pool_create(cs)
	if ptr == nil {
		return nil, lastError()
	}
	return &Pool{ptr: ptr}, nil
}

// Close destroys the underlying native SandboxPool.
func (p *Pool) Close() {
	if p.ptr != nil {
		C.songbox_pool_destroy(p.ptr)
		p.ptr = nil
	}
}

// CreateEnvs creates `count` live CoW environments sharing the mmap'd .cwasm module.
func (p *Pool) CreateEnvs(count uint64, baseSeed uint64, initConfigJSON string) ([]uint64, error) {
	if initConfigJSON == "" {
		initConfigJSON = "{}"
	}
	cs := C.CString(initConfigJSON)
	defer C.free(unsafe.Pointer(cs))
	raw := C.songbox_create_envs(p.ptr, C.uint64_t(count), C.uint64_t(baseSeed), cs)
	if raw == nil {
		return nil, lastError()
	}
	var ids []uint64
	if err := json.Unmarshal([]byte(takeCString(raw)), &ids); err != nil {
		return nil, err
	}
	return ids, nil
}

// ResetBatch resets a batch of environments in parallel.
func (p *Pool) ResetBatch(envIDs []uint64, seeds []uint64, configs []string) ([]StepOutcome, error) {
	idsB, _ := json.Marshal(envIDs)
	seedsB, _ := json.Marshal(seeds)
	cfgsB, _ := json.Marshal(configs)
	cIDs := C.CString(string(idsB))
	cSeeds := C.CString(string(seedsB))
	cCfgs := C.CString(string(cfgsB))
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cSeeds))
	defer C.free(unsafe.Pointer(cCfgs))

	raw := C.songbox_reset_batch(p.ptr, cIDs, cSeeds, cCfgs)
	if raw == nil {
		return nil, lastError()
	}
	var out []StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// StepBatch runs parallel vectorized steps across multiple environments.
func (p *Pool) StepBatch(envIDs []uint64, actions []string, transactional bool, fuelBudget uint64) ([]StepOutcome, error) {
	idsB, _ := json.Marshal(envIDs)
	actsB, _ := json.Marshal(actions)
	cIDs := C.CString(string(idsB))
	cActs := C.CString(string(actsB))
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cActs))

	tx := C.int32_t(0)
	if transactional {
		tx = 1
	}
	raw := C.songbox_step_batch(p.ptr, cIDs, cActs, tx, C.uint64_t(fuelBudget))
	if raw == nil {
		return nil, lastError()
	}
	var out []StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// StepTransactional runs a single step with automatic microsecond rollback on trap.
func (p *Pool) StepTransactional(envID uint64, actionJSON string, fuelBudget uint64) (StepOutcome, error) {
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	raw := C.songbox_step_transactional(p.ptr, C.uint64_t(envID), cAct, C.uint64_t(fuelBudget))
	if raw == nil {
		return StepOutcome{}, lastError()
	}
	var out StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return StepOutcome{}, err
	}
	return out, nil
}

// Snapshot captures an atomic (Memory, Globals, HostCtx) TripletSnapshot.
func (p *Pool) Snapshot(envID uint64) (uint64, error) {
	id := uint64(C.songbox_snapshot(p.ptr, C.uint64_t(envID)))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// Fork spawns a new environment from a snapshot ID.
func (p *Pool) Fork(snapshotID uint64, seedOffset *uint64) (uint64, error) {
	hasOffset := C.int32_t(0)
	offset := C.uint64_t(0)
	if seedOffset != nil {
		hasOffset = 1
		offset = C.uint64_t(*seedOffset)
	}
	id := uint64(C.songbox_fork(p.ptr, C.uint64_t(snapshotID), hasOffset, offset))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// ForkN spawns `count` sibling environments from a snapshot ID in one call.
func (p *Pool) ForkN(snapshotID uint64, count uint64, seedOffset *uint64) ([]uint64, error) {
	hasOffset := C.int32_t(0)
	offset := C.uint64_t(0)
	if seedOffset != nil {
		hasOffset = 1
		offset = C.uint64_t(*seedOffset)
	}
	raw := C.songbox_fork_n(p.ptr, C.uint64_t(snapshotID), C.uint64_t(count), hasOffset, offset)
	if raw == nil {
		return nil, lastError()
	}
	var ids []uint64
	if err := json.Unmarshal([]byte(takeCString(raw)), &ids); err != nil {
		return nil, err
	}
	return ids, nil
}

// Rollback restores an environment to a previously captured snapshot.
func (p *Pool) Rollback(envID uint64, snapshotID uint64) error {
	rc := C.songbox_rollback(p.ptr, C.uint64_t(envID), C.uint64_t(snapshotID))
	if rc != 0 {
		return lastError()
	}
	return nil
}

// StateHash returns the O(1) BLAKE3 canonical state hash hex string.
func (p *Pool) StateHash(envID uint64) (string, error) {
	raw := C.songbox_state_hash(p.ptr, C.uint64_t(envID))
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// StateHashBatch computes BLAKE3 canonical state hashes for a batch of environments in parallel.
func (p *Pool) StateHashBatch(envIDs []uint64) ([]string, error) {
	idsB, _ := json.Marshal(envIDs)
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	raw := C.songbox_state_hash_batch(p.ptr, cIDs)
	if raw == nil {
		return nil, lastError()
	}
	var out []string
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// Evaluate invokes the co-located guest_verify evaluator in linear memory.
func (p *Pool) Evaluate(envID uint64) (EvalOutcome, error) {
	raw := C.songbox_evaluate(p.ptr, C.uint64_t(envID))
	if raw == nil {
		return EvalOutcome{}, lastError()
	}
	var out EvalOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return EvalOutcome{}, err
	}
	return out, nil
}

// EvaluateBatch runs co-located guest_verify across multiple environments in parallel.
func (p *Pool) EvaluateBatch(envIDs []uint64) ([]EvalOutcome, error) {
	idsB, _ := json.Marshal(envIDs)
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	raw := C.songbox_evaluate_batch(p.ptr, cIDs)
	if raw == nil {
		return nil, lastError()
	}
	var out []EvalOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// RegisterHTTPStub registers a semantic HTTP stub response on the deterministic host bus.
func (p *Pool) RegisterHTTPStub(endpoint string, queryJSON string, responseJSON string) error {
	cEp := C.CString(endpoint)
	cQuery := C.CString(queryJSON)
	cResp := C.CString(responseJSON)
	defer C.free(unsafe.Pointer(cEp))
	defer C.free(unsafe.Pointer(cQuery))
	defer C.free(unsafe.Pointer(cResp))
	rc := C.songbox_register_http_stub(p.ptr, cEp, cQuery, cResp)
	if rc != 0 {
		return lastError()
	}
	return nil
}

// SnapshotStats returns adaptive CoW memory deduplication metrics for a snapshot ID.
func (p *Pool) SnapshotStats(snapshotID uint64) (SnapshotStats, error) {
	raw := C.songbox_snapshot_stats(p.ptr, C.uint64_t(snapshotID))
	if raw == nil {
		return SnapshotStats{}, lastError()
	}
	var st SnapshotStats
	if err := json.Unmarshal([]byte(takeCString(raw)), &st); err != nil {
		return SnapshotStats{}, err
	}
	return st, nil
}

// RemoveEnv releases one environment handle from the sharded pool table.
func (p *Pool) RemoveEnv(envID uint64) (bool, error) {
	rc := C.songbox_remove_env(p.ptr, C.uint64_t(envID))
	if rc < 0 {
		return false, lastError()
	}
	return rc == 1, nil
}

// RemoveEnvs releases a batch of environment handles in shard-grouped order.
func (p *Pool) RemoveEnvs(envIDs []uint64) (int64, error) {
	idsB, _ := json.Marshal(envIDs)
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	n := int64(C.songbox_remove_envs(p.ptr, cIDs))
	if n < 0 {
		return 0, lastError()
	}
	return n, nil
}

// RemoveSnapshot releases a stored snapshot handle from the sharded snapshot table.
func (p *Pool) RemoveSnapshot(snapshotID uint64) (bool, error) {
	rc := C.songbox_remove_snapshot(p.ptr, C.uint64_t(snapshotID))
	if rc < 0 {
		return false, lastError()
	}
	return rc == 1, nil
}

// ExportSnapshot serializes a snapshot as a sparse zero-suppressed SBSN v1 binary blob.
func (p *Pool) ExportSnapshot(snapshotID uint64) ([]byte, error) {
	var outLen C.size_t
	raw := C.songbox_export_snapshot(p.ptr, C.uint64_t(snapshotID), &outLen)
	if raw == nil {
		return nil, lastError()
	}
	defer C.songbox_bytes_free(raw, outLen)
	return C.GoBytes(unsafe.Pointer(raw), C.int(outLen)), nil
}

// ImportSnapshot validates and imports an SBSN v1 snapshot blob into this pool.
func (p *Pool) ImportSnapshot(blob []byte) (uint64, error) {
	if len(blob) == 0 {
		return 0, errors.New("songbox: empty snapshot blob")
	}
	id := uint64(C.songbox_import_snapshot(p.ptr, (*C.uint8_t)(unsafe.Pointer(&blob[0])), C.size_t(len(blob))))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// ExportMCPTools extracts MCP tool definitions from a SKILL.md directory.
func ExportMCPTools(skillDir string) (string, error) {
	cDir := C.CString(skillDir)
	defer C.free(unsafe.Pointer(cDir))
	raw := C.songbox_export_mcp_tools(cDir)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// HandleMCPRPC serves one MCP JSON-RPC 2.0 request against a sandboxed env.
func (p *Pool) HandleMCPRPC(skillDir string, envID uint64, requestJSON string, fuelBudget uint64) (string, error) {
	cDir := C.CString(skillDir)
	cReq := C.CString(requestJSON)
	defer C.free(unsafe.Pointer(cDir))
	defer C.free(unsafe.Pointer(cReq))
	raw := C.songbox_handle_mcp_rpc(p.ptr, cDir, C.uint64_t(envID), cReq, C.uint64_t(fuelBudget))
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// MetricsJSON returns pool and OpenTelemetry metrics as JSON.
func (p *Pool) MetricsJSON() (string, error) {
	raw := C.songbox_pool_metrics(p.ptr)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// FormatSummary provides a compact debug string for StepOutcome.
func (o StepOutcome) FormatSummary() string {
	return fmt.Sprintf("env=%d status=%d fuel=%d mem=%dB latency=%dus rolledBack=%v",
		o.EnvID, o.Status, o.FuelConsumed, o.MemoryBytes, o.LatencyUs, o.RolledBack)
}
