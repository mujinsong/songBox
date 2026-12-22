#ifndef SONGBOX_H
#define SONGBOX_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SongBoxPool SongBoxPool;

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

/* Executes a single transactional step (auto-rollback on trap); returns StepOutcome JSON. */
char* songbox_step_transactional(SongBoxPool* pool, uint64_t env_id, const char* action_json, uint64_t fuel_budget);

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

/* Exports MCP tool list JSON from a SKILL.md directory. */
char* songbox_export_mcp_tools(const char* skill_dir);

/* Handles an MCP JSON-RPC 2.0 request against a sandboxed env. */
char* songbox_handle_mcp_rpc(SongBoxPool* pool, const char* skill_dir, uint64_t env_id, const char* request_json, uint64_t fuel_budget);

/* Returns pool and OpenTelemetry metrics JSON snapshot. */
char* songbox_pool_metrics(SongBoxPool* pool);

#ifdef __cplusplus
}
#endif

#endif /* SONGBOX_H */
