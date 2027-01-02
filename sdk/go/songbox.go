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
	"math"
	"runtime"
	"strings"
	"sync"
	"unsafe"
)

// PoolConfig configures a SongBox Wasm SandboxPool via the Rust C-ABI engine.
type PoolConfig struct {
	WasmPath               string `json:"wasm_path"`
	CacheDir               string `json:"cache_dir,omitempty"`
	NumWorkers             int    `json:"num_workers,omitempty"`
	MaxMemoryBytes         int     `json:"max_memory_bytes,omitempty"`
	KeepResidentBytes      *uint64 `json:"keep_resident_bytes,omitempty"`
	MaxTrajectoryRecords   *uint64 `json:"max_trajectory_records,omitempty"`
	DefaultFuelBudget      uint64  `json:"default_fuel_budget,omitempty"`
	DefaultEpochDeadlineMs uint64 `json:"default_epoch_deadline_ms,omitempty"`
	BaseClockMs            uint64  `json:"base_clock_ms,omitempty"`
	ClockStepDeltaMs       uint64  `json:"clock_step_delta_ms,omitempty"`
	BaseClockMsPtr         *uint64 `json:"-"`
	ClockStepDeltaMsPtr    *uint64 `json:"-"`
	EagerStateHash         bool    `json:"eager_state_hash,omitempty"`
	Codec                  string `json:"codec,omitempty"`
	SkillDir               string `json:"skill_dir,omitempty"`
	AllowClock             *bool  `json:"allow_clock,omitempty"`
	AllowRNG               *bool  `json:"allow_rng,omitempty"`
	AllowMemFS             *bool  `json:"allow_memfs,omitempty"`
	AllowHTTP              *bool  `json:"allow_http,omitempty"`
	AllowOutbox            *bool  `json:"allow_outbox,omitempty"`
}

// Uint64Ptr returns a pointer to v for optional zero-capable SDK config fields.
func Uint64Ptr(v uint64) *uint64 {
	return &v
}

// BoolPtr returns a pointer to v for optional boolean SDK config fields.
func BoolPtr(v bool) *bool {
	return &v
}

// MarshalJSON preserves explicit zero values supplied via BaseClockMsPtr / ClockStepDeltaMsPtr.
func (cfg PoolConfig) MarshalJSON() ([]byte, error) {
	type poolConfigAlias PoolConfig
	type poolConfigWire struct {
		poolConfigAlias
		BaseClockMs      *uint64 `json:"base_clock_ms,omitempty"`
		ClockStepDeltaMs *uint64 `json:"clock_step_delta_ms,omitempty"`
	}
	wire := poolConfigWire{
		poolConfigAlias: poolConfigAlias(cfg),
	}
	if cfg.BaseClockMsPtr != nil {
		v := *cfg.BaseClockMsPtr
		wire.BaseClockMs = &v
	} else if cfg.BaseClockMs != 0 {
		v := cfg.BaseClockMs
		wire.BaseClockMs = &v
	}
	if cfg.ClockStepDeltaMsPtr != nil {
		v := *cfg.ClockStepDeltaMsPtr
		wire.ClockStepDeltaMs = &v
	} else if cfg.ClockStepDeltaMs != 0 {
		v := cfg.ClockStepDeltaMs
		wire.ClockStepDeltaMs = &v
	}
	return json.Marshal(wire)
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
	EnvID          uint64  `json:"env_id"`
	Status         int     `json:"status"`
	ReportJSON     string  `json:"report_json"`
	FuelConsumed   uint64  `json:"fuel_consumed"`
	LatencyUs      uint64  `json:"latency_us"`
	StateHashHex   string  `json:"state_hash_hex"`
	Score          float64 `json:"score"`
	HardGatePassed bool    `json:"hard_gate_passed"`
}

// GeneratedContract holds compressed MoonBit .mbti signatures and stub bindings.
type GeneratedContract struct {
	MBTI             string   `json:"mbti"`
	MoonBitStubs     string   `json:"moonbit_stubs"`
	KnownSymbols     []string `json:"known_symbols"`
	RawSchemaChars   int      `json:"raw_schema_chars"`
	MBTIChars        int      `json:"mbti_chars"`
	CompressionRatio float64  `json:"compression_ratio"`
}

// DistilledItem represents one distilled MoonBit static diagnostic entry.
type DistilledItem struct {
	ErrorCode  int64   `json:"error_code"`
	Loc        string  `json:"loc"`
	RawMessage string  `json:"raw_message"`
	Suggestion *string `json:"suggestion"`
}

// DistilledDiagnostics summarizes compact static check output for LLM self-healing.
type DistilledDiagnostics struct {
	OK              bool            `json:"ok"`
	CheckLatencyMs  float64         `json:"check_latency_ms"`
	ErrorCount      int             `json:"error_count"`
	CompactPrompt   string          `json:"compact_prompt"`
	EstimatedTokens int             `json:"estimated_tokens"`
	Items           []DistilledItem `json:"items"`
}

// CodeModeConfig configures a warm MoonBit CodeModeEngine instance.
type CodeModeConfig struct {
	WorkspaceDir     string `json:"workspace_dir"`
	CacheDir         string `json:"cache_dir,omitempty"`
	MoonBin          string `json:"moon_bin,omitempty"`
	MoonHome         string `json:"moon_home,omitempty"`
	MaxScriptBytes   uint64 `json:"max_script_bytes,omitempty"`
	CompileTimeoutMs uint64 `json:"compile_timeout_ms,omitempty"`
}

// CodeModeExecResult reports compilation, cache hit, Fuel, and result of a JIT skill run.
type CodeModeExecResult struct {
	OK           bool                  `json:"ok"`
	CacheHit     bool                  `json:"cache_hit"`
	CompileMs    float64               `json:"compile_ms"`
	ExecUs       uint64                `json:"exec_us"`
	ReturnValue  int32                 `json:"return_value"`
	FuelConsumed uint64                `json:"fuel_consumed"`
	SkillHash    string                `json:"skill_hash"`
	TrapKind     *string               `json:"trap_kind"`
	Diagnostics  *DistilledDiagnostics `json:"diagnostics"`
}

// CodeModeEngine wraps a native warm MoonBit static check + JIT .cwasm engine.
type CodeModeEngine struct {
	mu  sync.RWMutex
	ptr *C.SongBoxCodeMode
}

// SnapshotStats reports adaptive CoW memory deduplication metrics for one snapshot.
type SnapshotStats struct {
	LogicalBytes int  `json:"logical_bytes"`
	StoredBytes  int  `json:"stored_bytes"`
	ReusedPages  int  `json:"reused_pages"`
	IsCowTier    bool `json:"is_cow_tier"`
}

// OutboxEvent represents one committed transactional side-effect emitted by a guest env.
type OutboxEvent struct {
	Topic       string `json:"topic"`
	PayloadJSON string `json:"payload_json"`
	LogicalTsMs uint64 `json:"logical_ts_ms"`
}

// TrajectoryRecord captures one step's telemetry and state-hash transition.
type TrajectoryRecord struct {
	EnvID         uint64  `json:"env_id"`
	StepIdx       uint64  `json:"step_idx"`
	ActionName    string  `json:"action_name"`
	Status        int     `json:"status"`
	FuelConsumed  uint64  `json:"fuel_consumed"`
	MemoryBytes   int     `json:"memory_bytes"`
	LatencyUs     uint64  `json:"latency_us"`
	TrapKind      *string `json:"trap_kind"`
	RolledBack    bool    `json:"rolled_back"`
	PruneBranch   bool    `json:"prune_branch"`
	PrevStateHash string  `json:"prev_state_hash"`
	NextStateHash string  `json:"next_state_hash"`
}

// AtifSchemaVersion is the supported Harbor ATIF specification version.
const AtifSchemaVersion = "ATIF-v1.6"

// AtifExportOptions customizes exported Harbor ATIF-v1.6 trajectory metadata.
type AtifExportOptions struct {
	AgentName       string `json:"agent_name,omitempty"`
	AgentVersion    string `json:"agent_version,omitempty"`
	ModelName       string `json:"model_name,omitempty"`
	SessionIDPrefix string `json:"session_id_prefix,omitempty"`
	Notes           string `json:"notes,omitempty"`
}

// AtifAgent describes the agent metadata in an ATIF-v1.6 trajectory.
type AtifAgent struct {
	Name      string                 `json:"name"`
	Version   string                 `json:"version"`
	ModelName *string                `json:"model_name,omitempty"`
	Extra     map[string]interface{} `json:"extra,omitempty"`
}

// AtifToolCall describes one tool invocation (ATIF-v1.6 intentionally omits extra).
type AtifToolCall struct {
	ToolCallID   string                 `json:"tool_call_id"`
	FunctionName string                 `json:"function_name"`
	Arguments    map[string]interface{} `json:"arguments"`
}

// AtifObservationResult captures one tool result (ATIF-v1.6 intentionally omits extra).
type AtifObservationResult struct {
	SourceCallID *string `json:"source_call_id,omitempty"`
	Content      *string `json:"content,omitempty"`
}

// AtifObservation groups observation results returned for a step's tool calls.
type AtifObservation struct {
	Results []AtifObservationResult `json:"results"`
}

// AtifStepMetrics holds optional token/cost metrics for a step.
type AtifStepMetrics struct {
	PromptTokens     *uint64                `json:"prompt_tokens,omitempty"`
	CompletionTokens *uint64                `json:"completion_tokens,omitempty"`
	CachedTokens     *uint64                `json:"cached_tokens,omitempty"`
	CostUSD          *float64               `json:"cost_usd,omitempty"`
	Extra            map[string]interface{} `json:"extra,omitempty"`
}

// AtifStep represents one step in an ATIF-v1.6 trajectory.
type AtifStep struct {
	StepID           uint64                 `json:"step_id"`
	Timestamp        *string                `json:"timestamp,omitempty"`
	Source           string                 `json:"source"`
	ModelName        *string                `json:"model_name,omitempty"`
	ReasoningContent *string                `json:"reasoning_content,omitempty"`
	Message          string                 `json:"message"`
	ToolCalls        []AtifToolCall         `json:"tool_calls,omitempty"`
	Observation      *AtifObservation       `json:"observation,omitempty"`
	Metrics          *AtifStepMetrics       `json:"metrics,omitempty"`
	Extra            map[string]interface{} `json:"extra,omitempty"`
}

// AtifFinalMetrics summarizes episode-level metrics in an ATIF-v1.6 trajectory.
type AtifFinalMetrics struct {
	TotalPromptTokens     *uint64                `json:"total_prompt_tokens,omitempty"`
	TotalCompletionTokens *uint64                `json:"total_completion_tokens,omitempty"`
	TotalCachedTokens     *uint64                `json:"total_cached_tokens,omitempty"`
	TotalCostUSD          *float64               `json:"total_cost_usd,omitempty"`
	TotalSteps            *uint64                `json:"total_steps,omitempty"`
	Extra                 map[string]interface{} `json:"extra,omitempty"`
}

// AtifTrajectory represents a Harbor ATIF-v1.6 trajectory document.
type AtifTrajectory struct {
	SchemaVersion string                 `json:"schema_version"`
	SessionID     string                 `json:"session_id"`
	Agent         AtifAgent              `json:"agent"`
	Steps         []AtifStep             `json:"steps"`
	Notes         *string                `json:"notes,omitempty"`
	FinalMetrics  *AtifFinalMetrics      `json:"final_metrics,omitempty"`
	Extra         map[string]interface{} `json:"extra,omitempty"`
}

// TelemetrySnapshot mirrors the runtime atomic telemetry counters.
type TelemetrySnapshot struct {
	TotalSteps              uint64 `json:"total_steps"`
	TotalBatchCalls         uint64 `json:"total_batch_calls"`
	TotalSnapshots          uint64 `json:"total_snapshots"`
	TotalForks              uint64 `json:"total_forks"`
	TotalRollbacks          uint64 `json:"total_rollbacks"`
	TotalVerifications      uint64 `json:"total_verifications"`
	TotalTraps              uint64 `json:"total_traps"`
	TotalCompliancePruned   uint64 `json:"total_compliance_pruned"`
	TotalFuelConsumed       uint64 `json:"total_fuel_consumed"`
	MaxMemoryWatermarkBytes uint64 `json:"max_memory_watermark_bytes"`
	WorkerHotHits           uint64 `json:"worker_hot_hits"`
	WorkerHotMisses         uint64 `json:"worker_hot_misses"`
	RecordedTrajectories    int    `json:"recorded_trajectories"`
}

// BuildEnvOptions configures compiling a declarative YAML/JSON EnvSpec to MoonBit .wasm.
type BuildEnvOptions struct {
	OutputWasmPath      string `json:"output_wasm_path"`
	CacheDir            string `json:"cache_dir,omitempty"`
	SkillDir            string `json:"skill_dir,omitempty"`
	EmitAdjacentSkillMD bool   `json:"emit_adjacent_skill_md,omitempty"`
	KeepBuildDir        string `json:"keep_build_dir,omitempty"`
	MoonBin             string `json:"moon_bin,omitempty"`
	MoonHome            string `json:"moon_home,omitempty"`
	Optimize            *bool  `json:"optimize,omitempty"`
	CompileTimeoutMs    uint64 `json:"compile_timeout_ms,omitempty"`
}

// GeneratedEnvSources contains the rendered MoonBit source files and SKILL.md for an EnvSpec.
type GeneratedEnvSources struct {
	EnvCoreMBT       string `json:"env_core_mbt"`
	CustomEnvMBT     string `json:"custom_env_mbt"`
	CustomEnvMoonPkg string `json:"custom_env_moon_pkg"`
	SkillMD          string `json:"skill_md"`
}

// BuiltEnvArtifact reports the output paths, cache hit flag, and size of a compiled env.
type BuiltEnvArtifact struct {
	WasmPath     string  `json:"wasm_path"`
	SkillMDPath  *string `json:"skill_md_path"`
	WasmBytesLen int     `json:"wasm_bytes_len"`
	SpecHash     string  `json:"spec_hash"`
	CacheHit     bool    `json:"cache_hit"`
	CompileMs    float64 `json:"compile_ms"`
}

// PoolMetrics reports live environment/snapshot counts, artifact metadata, and telemetry.
type PoolMetrics struct {
	LiveEnvs                 int               `json:"live_envs"`
	StoredSnapshots          int               `json:"stored_snapshots"`
	WorkerSlots              int               `json:"worker_slots"`
	WasmBytesLen             int               `json:"wasm_bytes_len"`
	CwasmBytesLen            int               `json:"cwasm_bytes_len"`
	CwasmCacheHit            bool              `json:"cwasm_cache_hit"`
	ExportedMutGlobals       int               `json:"exported_mut_globals"`
	SnapshotStoredBytesTotal int               `json:"snapshot_stored_bytes_total"`
	CowSnapshotsCount        int               `json:"cow_snapshots_count"`
	Telemetry                TelemetrySnapshot `json:"telemetry"`
}

// Pool wraps a native Rust + Wasmtime SandboxPool handle.
type Pool struct {
	mu  sync.RWMutex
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
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	ptr := C.songbox_pool_create(cs)
	if ptr == nil {
		return nil, lastError()
	}
	return &Pool{ptr: ptr}, nil
}

func (p *Pool) rlockOpen() error {
	if p == nil {
		return errors.New("songbox: pool is closed or nil")
	}
	p.mu.RLock()
	if p.ptr == nil {
		p.mu.RUnlock()
		return errors.New("songbox: pool is closed or nil")
	}
	return nil
}

func (c *CodeModeEngine) rlockOpen() error {
	if c == nil {
		return errors.New("songbox: codemode engine is closed or nil")
	}
	c.mu.RLock()
	if c.ptr == nil {
		c.mu.RUnlock()
		return errors.New("songbox: codemode engine is closed or nil")
	}
	return nil
}

// Close destroys the underlying native SandboxPool.
func (p *Pool) Close() {
	if p == nil {
		return
	}
	p.mu.Lock()
	ptr := p.ptr
	p.ptr = nil
	p.mu.Unlock()
	if ptr == nil {
		return
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	C.songbox_pool_destroy(ptr)
}

// CreateEnvs creates `count` live CoW environments sharing the mmap'd .cwasm module.
func (p *Pool) CreateEnvs(count uint64, baseSeed uint64, initConfigJSON string) ([]uint64, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if initConfigJSON == "" {
		initConfigJSON = "{}"
	}
	cs := C.CString(initConfigJSON)
	defer C.free(unsafe.Pointer(cs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 && len(seeds) == 0 && len(configs) == 0 {
		return []StepOutcome{}, nil
	}
	if envIDs == nil {
		envIDs = []uint64{}
	}
	if seeds == nil {
		seeds = []uint64{}
	}
	if configs == nil {
		configs = []string{}
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	seedsB, err := json.Marshal(seeds)
	if err != nil {
		return nil, err
	}
	cfgsB, err := json.Marshal(configs)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	cSeeds := C.CString(string(seedsB))
	cCfgs := C.CString(string(cfgsB))
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cSeeds))
	defer C.free(unsafe.Pointer(cCfgs))

	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 && len(actions) == 0 {
		return []StepOutcome{}, nil
	}
	if envIDs == nil {
		envIDs = []uint64{}
	}
	if actions == nil {
		actions = []string{}
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	actsB, err := json.Marshal(actions)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	cActs := C.CString(string(actsB))
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cActs))

	tx := C.int32_t(0)
	if transactional {
		tx = 1
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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

// StepBatchSameAction broadcasts one action JSON across raw uint64 envIDs without marshaling ID/action arrays.
func (p *Pool) StepBatchSameAction(envIDs []uint64, actionJSON string, transactional bool, fuelBudget uint64) ([]StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return []StepOutcome{}, nil
	}
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	tx := C.int32_t(0)
	if transactional {
		tx = 1
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_step_batch_same_action(
		p.ptr,
		(*C.uint64_t)(unsafe.Pointer(&envIDs[0])),
		C.size_t(len(envIDs)),
		cAct,
		tx,
		C.uint64_t(fuelBudget),
	)
	if raw == nil {
		return nil, lastError()
	}
	var out []StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// Step runs a single non-transactional step against envID.
func (p *Pool) Step(envID uint64, actionJSON string, fuelBudget uint64) (StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return StepOutcome{}, err
	}
	defer p.mu.RUnlock()
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_step(p.ptr, C.uint64_t(envID), cAct, C.uint64_t(fuelBudget))
	if raw == nil {
		return StepOutcome{}, lastError()
	}
	var out StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return StepOutcome{}, err
	}
	return out, nil
}

// StepTransactional runs a single step with automatic microsecond rollback on trap.
func (p *Pool) StepTransactional(envID uint64, actionJSON string, fuelBudget uint64) (StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return StepOutcome{}, err
	}
	defer p.mu.RUnlock()
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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

// StepOptions configures per-step transactional rollback, fuel, and wall-clock epoch limits.
type StepOptions struct {
	Transactional   bool
	FuelBudget      uint64
	EpochDeadlineMs uint64
}

// StepWithOptions executes a single step with explicit transactional, fuel, and epoch deadline settings.
func (p *Pool) StepWithOptions(envID uint64, actionJSON string, opts StepOptions) (StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return StepOutcome{}, err
	}
	defer p.mu.RUnlock()
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	txFlag := C.int32_t(0)
	if opts.Transactional {
		txFlag = 1
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_step_with_options(
		p.ptr,
		C.uint64_t(envID),
		cAct,
		txFlag,
		C.uint64_t(opts.FuelBudget),
		C.uint64_t(opts.EpochDeadlineMs),
	)
	if raw == nil {
		return StepOutcome{}, lastError()
	}
	var out StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return StepOutcome{}, err
	}
	return out, nil
}

// StepBatchWithOptions runs parallel vectorized steps with explicit transactional, fuel, and epoch deadline settings.
func (p *Pool) StepBatchWithOptions(envIDs []uint64, actions []string, opts StepOptions) ([]StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 && len(actions) == 0 {
		return []StepOutcome{}, nil
	}
	if envIDs == nil {
		envIDs = []uint64{}
	}
	if actions == nil {
		actions = []string{}
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	actsB, err := json.Marshal(actions)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	cActs := C.CString(string(actsB))
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cActs))

	tx := C.int32_t(0)
	if opts.Transactional {
		tx = 1
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_step_batch_with_options(
		p.ptr,
		cIDs,
		cActs,
		tx,
		C.uint64_t(opts.FuelBudget),
		C.uint64_t(opts.EpochDeadlineMs),
	)
	if raw == nil {
		return nil, lastError()
	}
	var out []StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// StepBatchSameActionWithOptions broadcasts one action JSON with explicit transactional, fuel, and epoch deadline settings.
func (p *Pool) StepBatchSameActionWithOptions(envIDs []uint64, actionJSON string, opts StepOptions) ([]StepOutcome, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return []StepOutcome{}, nil
	}
	cAct := C.CString(actionJSON)
	defer C.free(unsafe.Pointer(cAct))
	tx := C.int32_t(0)
	if opts.Transactional {
		tx = 1
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_step_batch_same_action_with_options(
		p.ptr,
		(*C.uint64_t)(unsafe.Pointer(&envIDs[0])),
		C.size_t(len(envIDs)),
		cAct,
		tx,
		C.uint64_t(opts.FuelBudget),
		C.uint64_t(opts.EpochDeadlineMs),
	)
	if raw == nil {
		return nil, lastError()
	}
	var out []StepOutcome
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// Snapshot captures an atomic (Memory, Globals, HostCtx) TripletSnapshot.
func (p *Pool) Snapshot(envID uint64) (uint64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	id := uint64(C.songbox_snapshot(p.ptr, C.uint64_t(envID)))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// Fork spawns a new environment from a snapshot ID.
func (p *Pool) Fork(snapshotID uint64, seedOffset *uint64) (uint64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	hasOffset := C.int32_t(0)
	offset := C.uint64_t(0)
	if seedOffset != nil {
		hasOffset = 1
		offset = C.uint64_t(*seedOffset)
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	id := uint64(C.songbox_fork(p.ptr, C.uint64_t(snapshotID), hasOffset, offset))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// ForkN spawns `count` sibling environments from a snapshot ID in one call.
func (p *Pool) ForkN(snapshotID uint64, count uint64, seedOffset *uint64) ([]uint64, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	hasOffset := C.int32_t(0)
	offset := C.uint64_t(0)
	if seedOffset != nil {
		hasOffset = 1
		offset = C.uint64_t(*seedOffset)
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	rc := C.songbox_rollback(p.ptr, C.uint64_t(envID), C.uint64_t(snapshotID))
	if rc != 0 {
		return lastError()
	}
	return nil
}

// StateHash returns the O(1) BLAKE3 canonical state hash hex string.
func (p *Pool) StateHash(envID uint64) (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_state_hash(p.ptr, C.uint64_t(envID))
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// MemoryHash returns the BLAKE3 raw linear memory, globals, and host context hash hex string.
func (p *Pool) MemoryHash(envID uint64) (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_memory_hash(p.ptr, C.uint64_t(envID))
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// ReadMemFS reads a file from envID's copy-on-write MemFS.
// Returns (bytes, true, nil) when found (including empty files) or (nil, false, nil) when absent.
func (p *Pool) ReadMemFS(envID uint64, path string) ([]byte, bool, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, false, err
	}
	defer p.mu.RUnlock()
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cPath))
	var outLen C.size_t
	var found C.int32_t
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_read_memfs(p.ptr, C.uint64_t(envID), cPath, &outLen, &found)
	if found < 0 {
		return nil, false, lastError()
	}
	if found == 0 {
		return nil, false, nil
	}
	if outLen == 0 || raw == nil {
		return []byte{}, true, nil
	}
	defer C.songbox_bytes_free(raw, outLen)
	if uint64(outLen) > math.MaxInt32 {
		return nil, false, errors.New("songbox: memfs entry exceeds 2 GiB")
	}
	return C.GoBytes(unsafe.Pointer(raw), C.int(outLen)), true, nil
}

// WriteMemFS writes a file into envID's copy-on-write MemFS.
func (p *Pool) WriteMemFS(envID uint64, path string, data []byte) (bool, error) {
	if err := p.rlockOpen(); err != nil {
		return false, err
	}
	defer p.mu.RUnlock()
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cPath))
	var ptr *C.uint8_t
	if len(data) > 0 {
		ptr = (*C.uint8_t)(unsafe.Pointer(&data[0]))
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	rc := C.songbox_write_memfs(p.ptr, C.uint64_t(envID), cPath, ptr, C.size_t(len(data)))
	if rc < 0 {
		return false, lastError()
	}
	return rc == 1, nil
}

// DrainOutbox drains and returns all committed outbox events for envID.
func (p *Pool) DrainOutbox(envID uint64) ([]OutboxEvent, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_drain_outbox(p.ptr, C.uint64_t(envID))
	if raw == nil {
		return nil, lastError()
	}
	var out []OutboxEvent
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// DrainTrajectories drains and returns all buffered trajectory telemetry records.
func (p *Pool) DrainTrajectories() ([]TrajectoryRecord, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_drain_trajectories(p.ptr)
	if raw == nil {
		return nil, lastError()
	}
	var out []TrajectoryRecord
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// ExportTrajectoriesJSONL writes all buffered trajectory records as JSONL to path.
func (p *Pool) ExportTrajectoriesJSONL(path string) (int64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cPath))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	n := int64(C.songbox_export_trajectories_jsonl(p.ptr, cPath))
	if n < 0 {
		return 0, lastError()
	}
	return n, nil
}

// ExportATIFJSON exports one environment's full episode history as Harbor ATIF-v1.6 JSON.
func (p *Pool) ExportATIFJSON(envID uint64, opts *AtifExportOptions) (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	var cOpts *C.char
	if opts != nil {
		b, err := json.Marshal(opts)
		if err != nil {
			return "", err
		}
		cOpts = C.CString(string(b))
		defer C.free(unsafe.Pointer(cOpts))
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_export_atif_json(p.ptr, C.uint64_t(envID), cOpts)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// ExportATIF exports one environment's full episode history as a typed AtifTrajectory.
func (p *Pool) ExportATIF(envID uint64, opts *AtifExportOptions) (AtifTrajectory, error) {
	raw, err := p.ExportATIFJSON(envID, opts)
	if err != nil {
		return AtifTrajectory{}, err
	}
	var out AtifTrajectory
	if err := json.Unmarshal([]byte(raw), &out); err != nil {
		return AtifTrajectory{}, err
	}
	return out, nil
}

// ExportATIFBatch exports multiple environments' episode histories as typed AtifTrajectory values.
func (p *Pool) ExportATIFBatch(envIDs []uint64, opts *AtifExportOptions) ([]AtifTrajectory, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return []AtifTrajectory{}, nil
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	var cOpts *C.char
	if opts != nil {
		b, err := json.Marshal(opts)
		if err != nil {
			return nil, err
		}
		cOpts = C.CString(string(b))
		defer C.free(unsafe.Pointer(cOpts))
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_export_atif_batch_json(p.ptr, cIDs, cOpts)
	if raw == nil {
		return nil, lastError()
	}
	var out []AtifTrajectory
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// SaveATIF writes one environment's Harbor ATIF-v1.6 trajectory as pretty JSON; returns step count.
func (p *Pool) SaveATIF(envID uint64, path string, opts *AtifExportOptions) (int64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cPath))
	var cOpts *C.char
	if opts != nil {
		b, err := json.Marshal(opts)
		if err != nil {
			return 0, err
		}
		cOpts = C.CString(string(b))
		defer C.free(unsafe.Pointer(cOpts))
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	n := int64(C.songbox_write_atif_file(p.ptr, C.uint64_t(envID), cPath, cOpts))
	if n < 0 {
		return 0, lastError()
	}
	return n, nil
}

// ExportATIFJSONL writes multiple environments' Harbor ATIF-v1.6 trajectories as JSONL.
func (p *Pool) ExportATIFJSONL(envIDs []uint64, path string, opts *AtifExportOptions) (int64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	if envIDs == nil {
		envIDs = []uint64{}
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return 0, err
	}
	cIDs := C.CString(string(idsB))
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cIDs))
	defer C.free(unsafe.Pointer(cPath))
	var cOpts *C.char
	if opts != nil {
		b, err := json.Marshal(opts)
		if err != nil {
			return 0, err
		}
		cOpts = C.CString(string(b))
		defer C.free(unsafe.Pointer(cOpts))
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	n := int64(C.songbox_export_atif_jsonl(p.ptr, cIDs, cPath, cOpts))
	if n < 0 {
		return 0, lastError()
	}
	return n, nil
}

// Telemetry returns a typed snapshot of pool telemetry counters.
func (p *Pool) Telemetry() (TelemetrySnapshot, error) {
	if err := p.rlockOpen(); err != nil {
		return TelemetrySnapshot{}, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_telemetry_snapshot(p.ptr)
	if raw == nil {
		return TelemetrySnapshot{}, lastError()
	}
	var out TelemetrySnapshot
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return TelemetrySnapshot{}, err
	}
	return out, nil
}

// Metrics returns typed pool and OpenTelemetry metrics.
func (p *Pool) Metrics() (PoolMetrics, error) {
	raw, err := p.MetricsJSON()
	if err != nil {
		return PoolMetrics{}, err
	}
	var out PoolMetrics
	if err := json.Unmarshal([]byte(raw), &out); err != nil {
		return PoolMetrics{}, err
	}
	return out, nil
}

// StateHashBatch computes BLAKE3 canonical state hashes for a batch of environments in parallel.
func (p *Pool) StateHashBatch(envIDs []uint64) ([]string, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return []string{}, nil
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return EvalOutcome{}, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return []EvalOutcome{}, nil
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return nil, err
	}
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return err
	}
	defer p.mu.RUnlock()
	cEp := C.CString(endpoint)
	cQuery := C.CString(queryJSON)
	cResp := C.CString(responseJSON)
	defer C.free(unsafe.Pointer(cEp))
	defer C.free(unsafe.Pointer(cQuery))
	defer C.free(unsafe.Pointer(cResp))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	rc := C.songbox_register_http_stub(p.ptr, cEp, cQuery, cResp)
	if rc != 0 {
		return lastError()
	}
	return nil
}

// SnapshotStats returns adaptive CoW memory deduplication metrics for a snapshot ID.
func (p *Pool) SnapshotStats(snapshotID uint64) (SnapshotStats, error) {
	if err := p.rlockOpen(); err != nil {
		return SnapshotStats{}, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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
	if err := p.rlockOpen(); err != nil {
		return false, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	rc := C.songbox_remove_env(p.ptr, C.uint64_t(envID))
	if rc < 0 {
		return false, lastError()
	}
	return rc == 1, nil
}

// RemoveEnvs releases a batch of environment handles in shard-grouped order.
func (p *Pool) RemoveEnvs(envIDs []uint64) (int64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	if len(envIDs) == 0 {
		return 0, nil
	}
	idsB, err := json.Marshal(envIDs)
	if err != nil {
		return 0, err
	}
	cIDs := C.CString(string(idsB))
	defer C.free(unsafe.Pointer(cIDs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	n := int64(C.songbox_remove_envs(p.ptr, cIDs))
	if n < 0 {
		return 0, lastError()
	}
	return n, nil
}

// RemoveSnapshot releases a stored snapshot handle from the sharded snapshot table.
func (p *Pool) RemoveSnapshot(snapshotID uint64) (bool, error) {
	if err := p.rlockOpen(); err != nil {
		return false, err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	rc := C.songbox_remove_snapshot(p.ptr, C.uint64_t(snapshotID))
	if rc < 0 {
		return false, lastError()
	}
	return rc == 1, nil
}

// ExportSnapshot serializes a snapshot as a sparse zero-suppressed SBSN v1 binary blob.
func (p *Pool) ExportSnapshot(snapshotID uint64) ([]byte, error) {
	if err := p.rlockOpen(); err != nil {
		return nil, err
	}
	defer p.mu.RUnlock()
	var outLen C.size_t
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_export_snapshot(p.ptr, C.uint64_t(snapshotID), &outLen)
	if raw == nil {
		return nil, lastError()
	}
	defer C.songbox_bytes_free(raw, outLen)
	if uint64(outLen) > math.MaxInt32 {
		return nil, errors.New("songbox: snapshot exceeds 2 GiB")
	}
	return C.GoBytes(unsafe.Pointer(raw), C.int(outLen)), nil
}

// ImportSnapshot validates and imports an SBSN v1 snapshot blob into this pool.
func (p *Pool) ImportSnapshot(blob []byte) (uint64, error) {
	if err := p.rlockOpen(); err != nil {
		return 0, err
	}
	defer p.mu.RUnlock()
	if len(blob) == 0 {
		return 0, errors.New("songbox: empty snapshot blob")
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	id := uint64(C.songbox_import_snapshot(p.ptr, (*C.uint8_t)(unsafe.Pointer(&blob[0])), C.size_t(len(blob))))
	if id == 0 {
		return 0, lastError()
	}
	return id, nil
}

// ExportOpenAITools extracts OpenAI function-calling definitions from a SKILL.md directory.
func ExportOpenAITools(skillDir string) (string, error) {
	cDir := C.CString(skillDir)
	defer C.free(unsafe.Pointer(cDir))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_export_openai_tools(cDir)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// ExportMCPTools extracts MCP tool definitions from a SKILL.md directory.
func ExportMCPTools(skillDir string) (string, error) {
	cDir := C.CString(skillDir)
	defer C.free(unsafe.Pointer(cDir))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_export_mcp_tools(cDir)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// ExportSkillMBTI extracts a compact MoonBit .mbti contract from a SKILL.md directory.
func ExportSkillMBTI(skillDir string, pkgName string) (GeneratedContract, error) {
	if strings.TrimSpace(pkgName) == "" {
		pkgName = "songbox/skill"
	}
	cDir := C.CString(skillDir)
	cPkg := C.CString(pkgName)
	defer C.free(unsafe.Pointer(cDir))
	defer C.free(unsafe.Pointer(cPkg))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_skill_to_mbti(cDir, cPkg)
	if raw == nil {
		return GeneratedContract{}, lastError()
	}
	var out GeneratedContract
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return GeneratedContract{}, err
	}
	return out, nil
}

// SchemaToMBTI converts JSON Schema tool definitions into compact MoonBit .mbti signatures.
func SchemaToMBTI(pkgName string, toolsJSON string) (GeneratedContract, error) {
	if strings.TrimSpace(pkgName) == "" {
		pkgName = "songbox/skill"
	}
	cPkg := C.CString(pkgName)
	cTools := C.CString(toolsJSON)
	defer C.free(unsafe.Pointer(cPkg))
	defer C.free(unsafe.Pointer(cTools))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_schema_to_mbti(cPkg, cTools)
	if raw == nil {
		return GeneratedContract{}, lastError()
	}
	var out GeneratedContract
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return GeneratedContract{}, err
	}
	return out, nil
}

// NewCodeModeEngine creates a warm MoonBit CodeMode static check and JIT .cwasm engine.
func NewCodeModeEngine(cfg CodeModeConfig) (*CodeModeEngine, error) {
	b, err := json.Marshal(cfg)
	if err != nil {
		return nil, err
	}
	cs := C.CString(string(b))
	defer C.free(unsafe.Pointer(cs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	ptr := C.songbox_codemode_create(cs)
	if ptr == nil {
		return nil, lastError()
	}
	return &CodeModeEngine{ptr: ptr}, nil
}

// Close destroys the underlying native CodeModeEngine.
func (c *CodeModeEngine) Close() {
	if c == nil {
		return
	}
	c.mu.Lock()
	ptr := c.ptr
	c.ptr = nil
	c.mu.Unlock()
	if ptr == nil {
		return
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	C.songbox_codemode_destroy(ptr)
}

// RegisterSymbols adds known identifiers for Levenshtein typo suggestions.
func (c *CodeModeEngine) RegisterSymbols(symbols []string) error {
	if err := c.rlockOpen(); err != nil {
		return err
	}
	defer c.mu.RUnlock()
	if len(symbols) == 0 {
		return nil
	}
	b, err := json.Marshal(symbols)
	if err != nil {
		return err
	}
	cs := C.CString(string(b))
	defer C.free(unsafe.Pointer(cs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	if rc := C.songbox_codemode_register_symbols(c.ptr, cs); rc != 0 {
		return lastError()
	}
	return nil
}

// CheckAndDistill runs warm `moon check --output-json` and distills static errors.
func (c *CodeModeEngine) CheckAndDistill(scriptSrc string) (DistilledDiagnostics, error) {
	if err := c.rlockOpen(); err != nil {
		return DistilledDiagnostics{}, err
	}
	defer c.mu.RUnlock()
	cs := C.CString(scriptSrc)
	defer C.free(unsafe.Pointer(cs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_codemode_check_and_distill(c.ptr, cs)
	if raw == nil {
		return DistilledDiagnostics{}, lastError()
	}
	var out DistilledDiagnostics
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return DistilledDiagnostics{}, err
	}
	return out, nil
}

// RunScriptJIT compiles/promotes scriptSrc to .cwasm and executes skill_run(param).
func (c *CodeModeEngine) RunScriptJIT(scriptSrc string, param int32, fuelBudget uint64) (CodeModeExecResult, error) {
	return c.RunScriptJITWithOptions(scriptSrc, param, fuelBudget, 0)
}

// RunScriptJITWithOptions compiles/promotes scriptSrc and executes skill_run(param) with explicit Fuel and EpochDeadlineMs limits.
func (c *CodeModeEngine) RunScriptJITWithOptions(scriptSrc string, param int32, fuelBudget uint64, epochDeadlineMs uint64) (CodeModeExecResult, error) {
	if err := c.rlockOpen(); err != nil {
		return CodeModeExecResult{}, err
	}
	defer c.mu.RUnlock()
	cs := C.CString(scriptSrc)
	defer C.free(unsafe.Pointer(cs))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_codemode_run_jit_with_options(
		c.ptr,
		cs,
		C.int32_t(param),
		C.uint64_t(fuelBudget),
		C.uint64_t(epochDeadlineMs),
	)
	if raw == nil {
		return CodeModeExecResult{}, lastError()
	}
	var out CodeModeExecResult
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return CodeModeExecResult{}, err
	}
	return out, nil
}

// CachedSkillCount returns the number of JIT skills cached in memory.
func (c *CodeModeEngine) CachedSkillCount() uint64 {
	if err := c.rlockOpen(); err != nil {
		return 0
	}
	defer c.mu.RUnlock()
	return uint64(C.songbox_codemode_cached_count(c.ptr))
}

// HandleMCPRPC serves one MCP JSON-RPC 2.0 request against a sandboxed env.
func (p *Pool) HandleMCPRPC(skillDir string, envID uint64, requestJSON string, fuelBudget uint64) (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	cDir := C.CString(skillDir)
	cReq := C.CString(requestJSON)
	defer C.free(unsafe.Pointer(cDir))
	defer C.free(unsafe.Pointer(cReq))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_handle_mcp_rpc(p.ptr, cDir, C.uint64_t(envID), cReq, C.uint64_t(fuelBudget))
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// HandleMCPRPCWithOptions serves one MCP JSON-RPC 2.0 request with explicit Fuel and EpochDeadlineMs limits.
func (p *Pool) HandleMCPRPCWithOptions(skillDir string, envID uint64, requestJSON string, opts StepOptions) (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	cDir := C.CString(skillDir)
	cReq := C.CString(requestJSON)
	defer C.free(unsafe.Pointer(cDir))
	defer C.free(unsafe.Pointer(cReq))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_handle_mcp_rpc_with_options(
		p.ptr,
		cDir,
		C.uint64_t(envID),
		cReq,
		C.uint64_t(opts.FuelBudget),
		C.uint64_t(opts.EpochDeadlineMs),
	)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// MetricsJSON returns pool and OpenTelemetry metrics as JSON.
func (p *Pool) MetricsJSON() (string, error) {
	if err := p.rlockOpen(); err != nil {
		return "", err
	}
	defer p.mu.RUnlock()
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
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

// BuildEnvWasm compiles a declarative YAML or JSON EnvSpec into a native MoonBit .wasm artifact.
func BuildEnvWasm(specYAMLOrJSON string, opts BuildEnvOptions) (BuiltEnvArtifact, error) {
	b, err := json.Marshal(opts)
	if err != nil {
		return BuiltEnvArtifact{}, err
	}
	cSpec := C.CString(specYAMLOrJSON)
	cOpts := C.CString(string(b))
	defer C.free(unsafe.Pointer(cSpec))
	defer C.free(unsafe.Pointer(cOpts))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_build_env_wasm(cSpec, cOpts)
	if raw == nil {
		return BuiltEnvArtifact{}, lastError()
	}
	var out BuiltEnvArtifact
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return BuiltEnvArtifact{}, err
	}
	return out, nil
}

// ParseYAMLToJSON parses a YAML 1.2 core subset or JSON EnvSpec string into canonical JSON.
func ParseYAMLToJSON(specYAMLOrJSON string) (string, error) {
	cSpec := C.CString(specYAMLOrJSON)
	defer C.free(unsafe.Pointer(cSpec))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_parse_yaml_to_json(cSpec)
	if raw == nil {
		return "", lastError()
	}
	return takeCString(raw), nil
}

// RenderEnvSources validates a YAML/JSON EnvSpec and returns generated MoonBit sources and SKILL.md.
func RenderEnvSources(specYAMLOrJSON string) (GeneratedEnvSources, error) {
	cSpec := C.CString(specYAMLOrJSON)
	defer C.free(unsafe.Pointer(cSpec))
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	raw := C.songbox_render_env_sources(cSpec)
	if raw == nil {
		return GeneratedEnvSources{}, lastError()
	}
	var out GeneratedEnvSources
	if err := json.Unmarshal([]byte(takeCString(raw)), &out); err != nil {
		return GeneratedEnvSources{}, err
	}
	return out, nil
}
