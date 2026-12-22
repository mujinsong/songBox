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

	if err := pool.RegisterHTTPStub(
		"/risk/detail",
		`{"tier":"gold","account_id":"ACC-1001"}`,
		`{"risk_tier":"low","flag":"go_parity"}`,
	); err != nil {
		t.Fatalf("RegisterHTTPStub failed: %v", err)
	}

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

	// Verify ForkN, EvaluateBatch, SnapshotStats, RemoveEnvs & RemoveSnapshot parity.
	siblings, err := pool.ForkN(snap, 3, &offset)
	if err != nil || len(siblings) != 3 {
		t.Fatalf("ForkN failed: %v %v", siblings, err)
	}
	detailOut, err := pool.StepTransactional(siblings[0], `{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil || detailOut.Status != 0 {
		t.Fatalf("get_account_risk_detail failed: %v %+v", err, detailOut)
	}
	var detailBody map[string]any
	if err := json.Unmarshal([]byte(detailOut.ResponseJSON), &detailBody); err != nil {
		t.Fatalf("detail json invalid: %v", err)
	}
	dataMap := detailBody["data"].(map[string]any)
	stubMap := dataMap["risk_stub"].(map[string]any)
	if stubMap["flag"] != "go_parity" {
		t.Fatalf("expected stub flag go_parity, got %s", detailOut.ResponseJSON)
	}
	evals, err := pool.EvaluateBatch(siblings)
	if err != nil || len(evals) != 3 {
		t.Fatalf("EvaluateBatch failed: %v %v", evals, err)
	}
	stats, err := pool.SnapshotStats(snap)
	if err != nil || stats.LogicalBytes == 0 {
		t.Fatalf("SnapshotStats failed: %v %+v", err, stats)
	}
	removed, err := pool.RemoveEnvs(siblings)
	if err != nil || removed != 3 {
		t.Fatalf("RemoveEnvs failed: removed=%d err=%v", removed, err)
	}
	snapRemoved, err := pool.RemoveSnapshot(snap)
	if err != nil || !snapRemoved {
		t.Fatalf("RemoveSnapshot failed: removed=%v err=%v", snapRemoved, err)
	}

	// Verify sparse SBSN v1 ExportSnapshot / ImportSnapshot & tamper rejection.
	snapExport, err := pool.Snapshot(envs[0])
	if err != nil {
		t.Fatalf("Snapshot for export failed: %v", err)
	}
	blob, err := pool.ExportSnapshot(snapExport)
	if err != nil || len(blob) == 0 || len(blob) >= 48*1024 {
		t.Fatalf("ExportSnapshot failed or not sparse: len=%d err=%v", len(blob), err)
	}
	snapImported, err := pool.ImportSnapshot(blob)
	if err != nil {
		t.Fatalf("ImportSnapshot failed: %v", err)
	}
	importedEnv, err := pool.Fork(snapImported, nil)
	if err != nil {
		t.Fatalf("Fork imported snapshot failed: %v", err)
	}
	hOrig, _ := pool.StateHash(envs[0])
	hImp, _ := pool.StateHash(importedEnv)
	if hOrig != hImp {
		t.Fatalf("imported state hash mismatch: %s vs %s", hOrig, hImp)
	}
	badBlob := append([]byte(nil), blob...)
	badBlob[len(badBlob)/2] ^= 0xFF
	if _, err := pool.ImportSnapshot(badBlob); err == nil {
		t.Fatalf("expected error importing tampered snapshot blob")
	}
	_, _ = pool.RemoveEnv(importedEnv)
	_, _ = pool.RemoveSnapshot(snapExport)
	_, _ = pool.RemoveSnapshot(snapImported)

	metricsRaw, err := pool.MetricsJSON()
	if err != nil {
		t.Fatalf("MetricsJSON failed: %v", err)
	}
	var metrics map[string]any
	if err := json.Unmarshal([]byte(metricsRaw), &metrics); err != nil {
		t.Fatalf("MetricsJSON unmarshal failed: %v", err)
	}
	if int(metrics["live_envs"].(float64)) != 3 {
		t.Fatalf("expected 3 live_envs after RemoveEnvs, got %v", metrics["live_envs"])
	}
	if int(metrics["stored_snapshots"].(float64)) != 0 {
		t.Fatalf("expected 0 stored_snapshots after RemoveSnapshot, got %v", metrics["stored_snapshots"])
	}
}
