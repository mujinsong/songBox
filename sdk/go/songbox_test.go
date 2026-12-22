package songbox

import (
	"encoding/json"
	"path/filepath"
	"testing"
)

func TestPoolForkVerifierAndMCP(t *testing.T) {
	wasmPath, _ := filepath.Abs("../../moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm")
	skillDir, _ := filepath.Abs("../../moonbit/guest-sdk/src/finrisk_env")
	cacheDir := t.TempDir()

	pool, err := NewPool(PoolConfig{
		WasmPath:          wasmPath,
		CacheDir:          cacheDir,
		NumWorkers:        4,
		MaxMemoryBytes:    2 * 1024 * 1024,
		DefaultFuelBudget: 2_000_000,
	})
	if err != nil {
		t.Fatalf("NewPool failed: %v", err)
	}
	defer pool.Close()

	envs, err := pool.CreateEnvs(2, 42, "{}")
	if err != nil || len(envs) != 2 {
		t.Fatalf("CreateEnvs failed: %v %v", envs, err)
	}

	outs, err := pool.StepBatch(
		envs,
		[]string{
			`{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`,
			`{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`,
		},
		true,
		0,
	)
	if err != nil {
		t.Fatalf("StepBatch failed: %v", err)
	}
	if outs[0].Status != 0 || outs[1].Status != 0 {
		t.Fatalf("unexpected statuses: %+v", outs)
	}

	// Fork & verify ComplianceDFA pruning on illegal branch.
	snap, err := pool.Snapshot(envs[0])
	if err != nil {
		t.Fatalf("Snapshot failed: %v", err)
	}
	offset := uint64(7)
	badBranch, err := pool.Fork(snap, &offset)
	if err != nil {
		t.Fatalf("Fork failed: %v", err)
	}
	badOut, err := pool.StepTransactional(badBranch, `{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil {
		t.Fatalf("StepTransactional failed: %v", err)
	}
	if badOut.Status != 2 || !badOut.PruneBranch {
		t.Fatalf("expected ComplianceViolation prune, got %+v", badOut)
	}

	// Fuel trap rollback leaves pre-trap hash intact.
	preHash, _ := pool.StateHash(envs[0])
	trap, err := pool.StepTransactional(envs[0], `{"action":"__test_infinite_loop","args":{}}`, 50_000)
	if err != nil {
		t.Fatalf("infinite loop call failed: %v", err)
	}
	if trap.TrapKind == nil || *trap.TrapKind != "OutOfFuel" || !trap.RolledBack {
		t.Fatalf("expected OutOfFuel rollback, got %+v", trap)
	}
	postHash, _ := pool.StateHash(envs[0])
	if preHash != postHash {
		t.Fatalf("state hash drifted after rollback: %s vs %s", preHash, postHash)
	}

	// Co-located evaluator & MCP JSON-RPC bridge.
	evalOut, err := pool.Evaluate(badBranch)
	if err != nil {
		t.Fatalf("Evaluate failed: %v", err)
	}
	var report map[string]any
	if err := json.Unmarshal([]byte(evalOut.ReportJSON), &report); err != nil {
		t.Fatalf("unmarshal report failed: %v", err)
	}
	if report["hard_gate_passed"] != false {
		t.Fatalf("expected hard_gate_passed=false for poisoned branch")
	}

	toolsJSON, err := ExportMCPTools(skillDir)
	if err != nil || len(toolsJSON) < 50 {
		t.Fatalf("ExportMCPTools failed: %v", err)
	}
	rpcResp, err := pool.HandleMCPRPC(
		skillDir,
		envs[1],
		`{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"lookup_customer","arguments":{"user_id":"USR-1001"}}}`,
		500_000,
	)
	if err != nil {
		t.Fatalf("HandleMCPRPC failed: %v", err)
	}
	var rpc map[string]any
	if err := json.Unmarshal([]byte(rpcResp), &rpc); err != nil {
		t.Fatalf("invalid rpc json: %v", err)
	}
	res := rpc["result"].(map[string]any)
	if res["isError"] != false {
		t.Fatalf("unexpected MCP error: %s", rpcResp)
	}
}
