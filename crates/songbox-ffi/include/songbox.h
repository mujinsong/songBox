#ifndef SONGBOX_H
#define SONGBOX_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SongBoxPool SongBoxPool;
typedef struct SongBoxCodeMode SongBoxCodeMode;

/* Returns heap-allocated UTF-8 error string (free with songbox_string_free) or NULL. */
char* songbox_last_error(void);

/* Frees a UTF-8 string returned by any songbox_* function. */
void songbox_string_free(char* s);

/* Creates a SandboxPool from a JSON PoolConfig object. Returns NULL on error. */
SongBoxPool* songbox_pool_create(const char* config_json);

/* Destroys a SandboxPool handle. */
void songbox_pool_destroy(SongBoxPool* pool);

/* Creates `count` envs sharing precompiled .cwasm mmap; returns JSON array of env IDs. */
char* songbox_create_envs(SongBoxPool* pool, uint64_t count, uint64_t base_seed, const char* init_config_json);

/* Resets a batch of envs. `env_ids_json`: [1,2,...], `seeds_json`: [10,20,...], `configs_json`: ["{}","{}"]. */
char* songbox_reset_batch(SongBoxPool* pool, const char* env_ids_json, const char* seeds_json, const char* configs_json);

/* Executes a vectorized parallel batch of steps; returns JSON array of StepOutcome. */
char* songbox_step_batch(SongBoxPool* pool, const char* env_ids_json, const char* actions_json, int32_t transactional, uint64_t fuel_budget);

/* Executes a vectorized parallel batch of steps with explicit epoch deadline in ms (0 = default). */
char* songbox_step_batch_with_options(SongBoxPool* pool, const char* env_ids_json, const char* actions_json, int32_t transactional, uint64_t fuel_budget, uint64_t epoch_deadline_ms);

/* Executes a vectorized parallel broadcast step using raw uint64_t env IDs with zero JSON array marshaling. */
char* songbox_step_batch_same_action(SongBoxPool* pool, const uint64_t* env_ids, size_t count, const char* action_json, int32_t transactional, uint64_t fuel_budget);

/* Executes a vectorized parallel broadcast step with explicit epoch deadline in ms (0 = default). */
char* songbox_step_batch_same_action_with_options(SongBoxPool* pool, const uint64_t* env_ids, size_t count, const char* action_json, int32_t transactional, uint64_t fuel_budget, uint64_t epoch_deadline_ms);

/* Executes a single non-transactional step; returns StepOutcome JSON. */
char* songbox_step(SongBoxPool* pool, uint64_t env_id, const char* action_json, uint64_t fuel_budget);

/* Executes a single transactional step (auto-rollback on trap); returns StepOutcome JSON. */
char* songbox_step_transactional(SongBoxPool* pool, uint64_t env_id, const char* action_json, uint64_t fuel_budget);

/* Executes a single step with explicit transactional flag, fuel budget, and epoch deadline in ms (0 = default). */
char* songbox_step_with_options(SongBoxPool* pool, uint64_t env_id, const char* action_json, int32_t transactional, uint64_t fuel_budget, uint64_t epoch_deadline_ms);

/* Captures an atomic TripletSnapshot (Memory + Globals + HostCtx); returns snapshot ID (0 on error). */
uint64_t songbox_snapshot(SongBoxPool* pool, uint64_t env_id);

/* Forks a new env from snapshot_id (pass has_seed_offset=0 for O(1) CoW Arc fork); returns env ID (0 on error). */
uint64_t songbox_fork(SongBoxPool* pool, uint64_t snapshot_id, int32_t has_seed_offset, uint64_t seed_offset);

/* Forks `count` new envs from snapshot_id; returns JSON array of env IDs. */
char* songbox_fork_n(SongBoxPool* pool, uint64_t snapshot_id, uint64_t count, int32_t has_seed_offset, uint64_t seed_offset);

/* Rolls back env_id to snapshot_id. Returns 0 on success, -1 on error. */
int32_t songbox_rollback(SongBoxPool* pool, uint64_t env_id, uint64_t snapshot_id);

/* Returns O(1) BLAKE3 canonical state hash hex string for env_id. */
char* songbox_state_hash(SongBoxPool* pool, uint64_t env_id);

/* Returns BLAKE3 raw linear memory + globals + host context hash hex string for env_id. */
char* songbox_memory_hash(SongBoxPool* pool, uint64_t env_id);

/* Reads a file from env_id's MemFS. Sets *out_found = 1 (found), 0 (missing), -1 (error). Free non-NULL return with songbox_bytes_free. */
uint8_t* songbox_read_memfs(SongBoxPool* pool, uint64_t env_id, const char* path, size_t* out_len, int32_t* out_found);

/* Writes a file into env_id's MemFS. Returns 1 (written), 0 (rejected by policy/quota), -1 (error). */
int32_t songbox_write_memfs(SongBoxPool* pool, uint64_t env_id, const char* path, const uint8_t* data, size_t len);

/* Drains committed outbox events for env_id as JSON array. */
char* songbox_drain_outbox(SongBoxPool* pool, uint64_t env_id);

/* Drains recorded trajectory ring buffer entries as JSON array. */
char* songbox_drain_trajectories(SongBoxPool* pool);

/* Exports buffered trajectory records as JSONL to path; returns count written (>= 0), or -1 on error. */
int64_t songbox_export_trajectories_jsonl(SongBoxPool* pool, const char* path);

/* Exports one environment's episode history as Harbor ATIF-v1.6 JSON (opts_json may be NULL). */
char* songbox_export_atif_json(SongBoxPool* pool, uint64_t env_id, const char* opts_json);

/* Exports multiple environments' episode histories as a JSON array of Harbor ATIF-v1.6 trajectories. */
char* songbox_export_atif_batch_json(SongBoxPool* pool, const char* env_ids_json, const char* opts_json);

/* Writes one environment's Harbor ATIF-v1.6 trajectory as pretty JSON; returns step count (>= 0), or -1 on error. */
int64_t songbox_write_atif_file(SongBoxPool* pool, uint64_t env_id, const char* path, const char* opts_json);

/* Exports multiple environments' Harbor ATIF-v1.6 trajectories as JSONL; returns count written (>= 0), or -1 on error. */
int64_t songbox_export_atif_jsonl(SongBoxPool* pool, const char* env_ids_json, const char* path, const char* opts_json);

/* Returns TelemetrySnapshot JSON counters. */
char* songbox_telemetry_snapshot(SongBoxPool* pool);

/* Computes BLAKE3 canonical state hashes for a batch of env IDs in parallel; returns JSON array. */
char* songbox_state_hash_batch(SongBoxPool* pool, const char* env_ids_json);

/* Runs co-located guest_verify; returns EvalOutcome JSON. */
char* songbox_evaluate(SongBoxPool* pool, uint64_t env_id);

/* Runs co-located guest_verify across a batch of env IDs in parallel; returns JSON array of EvalOutcome. */
char* songbox_evaluate_batch(SongBoxPool* pool, const char* env_ids_json);

/* Registers a semantic HTTP stub response. Returns 0 on success, -1 on error. */
int32_t songbox_register_http_stub(SongBoxPool* pool, const char* endpoint, const char* query_json, const char* response_json);

/* Returns snapshot CoW memory stats JSON {"logical_bytes", "stored_bytes", "reused_pages", "is_cow_tier"}. */
char* songbox_snapshot_stats(SongBoxPool* pool, uint64_t snapshot_id);

/* Removes one environment. Returns 1 if removed, 0 if not found, -1 on error. */
int32_t songbox_remove_env(SongBoxPool* pool, uint64_t env_id);

/* Removes a batch of environments. Returns count removed (>= 0), or -1 on error. */
int64_t songbox_remove_envs(SongBoxPool* pool, const char* env_ids_json);

/* Removes one snapshot. Returns 1 if removed, 0 if not found, -1 on error. */
int32_t songbox_remove_snapshot(SongBoxPool* pool, uint64_t snapshot_id);

/* Exports a sparse zero-suppressed SBSN v1 snapshot blob (free with songbox_bytes_free). */
uint8_t* songbox_export_snapshot(SongBoxPool* pool, uint64_t snapshot_id, size_t* out_len);

/* Frees a byte buffer returned by songbox_export_snapshot. */
void songbox_bytes_free(uint8_t* ptr, size_t len);

/* Imports and verifies an SBSN v1 snapshot blob; returns new snapshot ID (0 on error). */
uint64_t songbox_import_snapshot(SongBoxPool* pool, const uint8_t* data, size_t len);

/* Exports OpenAI function-calling tool list JSON from a SKILL.md directory. */
char* songbox_export_openai_tools(const char* skill_dir);

/* Exports MCP tool list JSON from a SKILL.md directory. */
char* songbox_export_mcp_tools(const char* skill_dir);

/* Exports compact MoonBit .mbti contract JSON from a SKILL.md directory. */
char* songbox_skill_to_mbti(const char* skill_dir, const char* pkg_name);

/* Converts JSON Schema tool contracts into compact MoonBit .mbti JSON. */
char* songbox_schema_to_mbti(const char* pkg_name, const char* tools_json);

/* Creates a warm CodeModeEngine from JSON config {"workspace_dir","cache_dir","moon_bin","moon_home"}. */
SongBoxCodeMode* songbox_codemode_create(const char* config_json);

/* Destroys a CodeModeEngine handle. */
void songbox_codemode_destroy(SongBoxCodeMode* engine);

/* Registers extra known symbols JSON array for diagnostic fuzzy matching. Returns 0 on success, -1 on error. */
int32_t songbox_codemode_register_symbols(SongBoxCodeMode* engine, const char* symbols_json);

/* Runs warm `moon check --output-json` and returns distilled diagnostics JSON. */
char* songbox_codemode_check_and_distill(SongBoxCodeMode* engine, const char* script_src);

/* Compiles/promotes script_src to .cwasm and executes skill_run(param); returns CodeModeExecResult JSON. */
char* songbox_codemode_run_jit(SongBoxCodeMode* engine, const char* script_src, int32_t param, uint64_t fuel_budget);

/* Compiles/promotes script_src and executes skill_run(param) with explicit wall-clock epoch deadline in ms (0 = default). */
char* songbox_codemode_run_jit_with_options(SongBoxCodeMode* engine, const char* script_src, int32_t param, uint64_t fuel_budget, uint64_t epoch_deadline_ms);

/* Returns number of cached JIT skills held in memory. */
uint64_t songbox_codemode_cached_count(SongBoxCodeMode* engine);

/* Handles an MCP JSON-RPC 2.0 request against a sandboxed env. */
char* songbox_handle_mcp_rpc(SongBoxPool* pool, const char* skill_dir, uint64_t env_id, const char* request_json, uint64_t fuel_budget);

/* Handles an MCP JSON-RPC 2.0 request with explicit Fuel and wall-clock epoch deadline in ms (0 = default). */
char* songbox_handle_mcp_rpc_with_options(SongBoxPool* pool, const char* skill_dir, uint64_t env_id, const char* request_json, uint64_t fuel_budget, uint64_t epoch_deadline_ms);

/* Returns pool and OpenTelemetry metrics JSON snapshot. */
char* songbox_pool_metrics(SongBoxPool* pool);

/* Compiles a declarative YAML or JSON EnvSpec string into a native MoonBit .wasm artifact. */
char* songbox_build_env_wasm(const char* spec_str, const char* opts_json);

/* Parses a YAML 1.2 core subset or JSON EnvSpec string into canonical JSON. */
char* songbox_parse_yaml_to_json(const char* spec_str);

/* Validates a YAML/JSON EnvSpec and renders MoonBit sources plus SKILL.md as JSON. */
char* songbox_render_env_sources(const char* spec_str);

#ifdef __cplusplus
}
#endif

#endif /* SONGBOX_H */
