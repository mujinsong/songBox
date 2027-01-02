package songbox

import (
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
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

	outs, err := pool.StepBatchSameAction(
		envs,
		`{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`,
		true,
		0,
	)
	if err != nil {
		t.Fatalf("StepBatchSameAction failed: %v", err)
	}
	if outs[0].Status != 0 || outs[1].Status != 0 {
		t.Fatalf("unexpected statuses: %+v", outs)
	}
	if emptyOuts, err := pool.StepBatchSameAction(nil, `{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`, true, 0); err != nil || len(emptyOuts) != 0 {
		t.Fatalf("expected empty StepBatchSameAction result, got %+v err=%v", emptyOuts, err)
	}
	lkOuts, err := pool.StepBatch(
		envs,
		[]string{
			`{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`,
			`{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`,
		},
		true,
		0,
	)
	if err != nil || lkOuts[0].Status != 0 || lkOuts[1].Status != 0 {
		t.Fatalf("StepBatch lookup failed: %v %+v", err, lkOuts)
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
	if evalOut.HardGatePassed || evalOut.Score != 0.0 {
		t.Fatalf("expected EvalOutcome score=0.0 hard_gate_passed=false, got %+v", evalOut)
	}
	var report map[string]any
	if err := json.Unmarshal([]byte(evalOut.ReportJSON), &report); err != nil {
		t.Fatalf("unmarshal report failed: %v", err)
	}
	if report["hard_gate_passed"] != false {
		t.Fatalf("expected hard_gate_passed=false for poisoned branch")
	}

	// Compliant gold branch reports native EvalOutcome Score=1.0 and HardGatePassed=true.
	goldBranch, err := pool.Fork(snap, nil)
	if err != nil {
		t.Fatalf("Fork goldBranch failed: %v", err)
	}
	goldSeq := []string{
		`{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}`,
		`{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}`,
		`{"action":"request_otp_challenge","args":{"account_id":"ACC-1001"}}`,
	}
	var otpCode string
	for i, act := range goldSeq {
		so, err := pool.StepTransactional(goldBranch, act, 0)
		if err != nil || so.Status != 0 {
			t.Fatalf("gold step %d failed: %v %+v", i, err, so)
		}
		if i == 2 {
			var m map[string]any
			_ = json.Unmarshal([]byte(so.ResponseJSON), &m)
			otpCode = m["data"].(map[string]any)["otp_code"].(string)
		}
	}
	for _, act := range []string{
		`{"action":"verify_otp_challenge","args":{"account_id":"ACC-1001","otp_code":"` + otpCode + `"}}`,
		`{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000}}`,
		`{"action":"submit_resolution","args":{"account_id":"ACC-1001","claimed_unfrozen":true,"claimed_refund_cents":68000,"claimed_escalated":false,"summary":"ok"}}`,
	} {
		so, err := pool.StepTransactional(goldBranch, act, 0)
		if err != nil || so.Status != 0 {
			t.Fatalf("gold tail step failed: %v %+v", err, so)
		}
	}
	goldEval, err := pool.Evaluate(goldBranch)
	if err != nil {
		t.Fatalf("gold Evaluate failed: %v", err)
	}
	if !goldEval.HardGatePassed || goldEval.Score != 1.0 {
		t.Fatalf("expected gold score=1.0 hard_gate_passed=true, got %+v", goldEval)
	}
	// Round 8 Go parity: DrainOutbox, MemoryHash, ReadMemFS/WriteMemFS (incl. 0-byte & missing), DrainTrajectories.
	events, err := pool.DrainOutbox(goldBranch)
	if err != nil || len(events) < 2 {
		t.Fatalf("DrainOutbox failed: events=%+v err=%v", events, err)
	}
	mh, err := pool.MemoryHash(goldBranch)
	if err != nil || len(mh) != 64 {
		t.Fatalf("MemoryHash failed: %q err=%v", mh, err)
	}
	if ok, err := pool.WriteMemFS(goldBranch, "/tmp/go.txt", []byte("hello")); err != nil || !ok {
		t.Fatalf("WriteMemFS failed: ok=%v err=%v", ok, err)
	}
	if data, found, err := pool.ReadMemFS(goldBranch, "/tmp/go.txt"); err != nil || !found || string(data) != "hello" {
		t.Fatalf("ReadMemFS non-empty failed: data=%q found=%v err=%v", string(data), found, err)
	}
	if ok, err := pool.WriteMemFS(goldBranch, "/tmp/empty.txt", []byte{}); err != nil || !ok {
		t.Fatalf("WriteMemFS empty failed: ok=%v err=%v", ok, err)
	}
	if data, found, err := pool.ReadMemFS(goldBranch, "/tmp/empty.txt"); err != nil || !found || len(data) != 0 {
		t.Fatalf("ReadMemFS empty failed: data=%v found=%v err=%v", data, found, err)
	}
	if _, found, err := pool.ReadMemFS(goldBranch, "/tmp/missing.txt"); err != nil || found {
		t.Fatalf("ReadMemFS missing failed: found=%v err=%v", found, err)
	}
	trajs, err := pool.DrainTrajectories()
	if err != nil || len(trajs) == 0 {
		t.Fatalf("DrainTrajectories failed: len=%d err=%v", len(trajs), err)
	}
	_, _ = pool.RemoveEnv(goldBranch)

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

func copyDir(t *testing.T, src, dst string) {
	t.Helper()
	err := filepath.Walk(src, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(src, path)
		if err != nil {
			return err
		}
		// Skip build artifacts inside workspace copies.
		if rel == "target" || strings.HasPrefix(rel, "target"+string(os.PathSeparator)) {
			if info.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		target := filepath.Join(dst, rel)
		if info.IsDir() {
			return os.MkdirAll(target, info.Mode())
		}
		in, err := os.Open(path)
		if err != nil {
			return err
		}
		defer in.Close()
		out, err := os.OpenFile(target, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, info.Mode())
		if err != nil {
			return err
		}
		defer out.Close()
		_, err = io.Copy(out, in)
		return err
	})
	if err != nil {
		t.Fatalf("copyDir failed: %v", err)
	}
}

func TestSkillDirPolicyAndCodeModeParity(t *testing.T) {
	wasmPath, _ := filepath.Abs("../../moonbit/guest-sdk/target/wasm/release/build/finrisk_env/finrisk_env.wasm")
	skillDir, _ := filepath.Abs("../../moonbit/guest-sdk/src/finrisk_env")
	wsSrc, _ := filepath.Abs("../../moonbit/codemode-workspace")
	moonBin, _ := filepath.Abs("../../.toolchains/moon/bin/moon")
	moonHome, _ := filepath.Abs("../../.toolchains/moon")
	if _, err := os.Stat(moonBin); err != nil {
		moonBin = "moon"
		moonHome = os.Getenv("MOON_HOME")
	}

	// ExportOpenAITools, ExportSkillMBTI, SchemaToMBTI parity.
	openaiTools, err := ExportOpenAITools(skillDir)
	if err != nil || !strings.Contains(openaiTools, "lookup_customer") {
		t.Fatalf("ExportOpenAITools failed: %v", err)
	}
	skillMBTI, err := ExportSkillMBTI(skillDir, "songbox/finrisk")
	if err != nil || !strings.Contains(skillMBTI.MBTI, "fn verify_kyc(") {
		t.Fatalf("ExportSkillMBTI failed: %v %+v", err, skillMBTI)
	}
	contract, err := SchemaToMBTI("songbox/demo", `[{"name":"issue_refund","description":"Refund an order in integer cents","input_schema":{"type":"object","properties":{"account_id":{"type":"string"},"amount_cents":{"type":"integer"}},"required":["account_id","amount_cents"]},"returns":"Result[String, String]"}]`)
	if err != nil || contract.CompressionRatio <= 2.0 {
		t.Fatalf("SchemaToMBTI failed: %v %+v", err, contract)
	}

	// Least-privilege PoolConfig.SkillDir strips HTTP/memfs/outbox when not declared.
	restrictedDir := t.TempDir()
	restrictedSkill := "---\nname: restricted_finrisk\nversion: 1.0.0\ndescription: Minimal skill\ncapabilities:\n  - clock\n  - rng\n---\n\n## Tools\n- `verify_kyc`: `{\"user_id\": string, \"kyc_pin\": string}` — Verify KYC\n- `get_account_risk_detail`: `{\"account_id\": string}` — Get risk detail\n"
	if err := os.WriteFile(filepath.Join(restrictedDir, "SKILL.md"), []byte(restrictedSkill), 0644); err != nil {
		t.Fatalf("write restricted SKILL.md failed: %v", err)
	}
	rPool, err := NewPool(PoolConfig{
		WasmPath:   wasmPath,
		CacheDir:   t.TempDir(),
		NumWorkers: 2,
		SkillDir:   restrictedDir,
	})
	if err != nil {
		t.Fatalf("NewPool with SkillDir failed: %v", err)
	}
	defer rPool.Close()
	_ = rPool.RegisterHTTPStub("/risk/detail", `{"tier":"gold","account_id":"ACC-1001"}`, `{"flag":"should_be_blocked"}`)
	envs, err := rPool.CreateEnvs(1, 7, "{}")
	if err != nil {
		t.Fatalf("CreateEnvs failed: %v", err)
	}
	_, err = rPool.StepTransactional(envs[0], `{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`, 0)
	if err != nil {
		t.Fatalf("verify_kyc failed: %v", err)
	}
	detail, err := rPool.StepTransactional(envs[0], `{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil || !strings.Contains(detail.ResponseJSON, "local_default") {
		t.Fatalf("expected HTTP capability to be blocked by SkillDir policy, got %+v err=%v", detail, err)
	}

	// MCP 2024-11-05 ping + notifications + batch array parity.
	batchResp, err := rPool.HandleMCPRPC(
		restrictedDir,
		envs[0],
		`[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":2,"method":"tools/list"}]`,
		0,
	)
	if err != nil {
		t.Fatalf("HandleMCPRPC batch failed: %v", err)
	}
	var batch []map[string]any
	if err := json.Unmarshal([]byte(batchResp), &batch); err != nil || len(batch) != 2 {
		t.Fatalf("expected 2 responses (notification omitted), got %s err=%v", batchResp, err)
	}

	// CodeModeEngine: static check + typo distillation + warm JIT + cross-restart disk cache.
	wsCopy := filepath.Join(t.TempDir(), "ws")
	copyDir(t, wsSrc, wsCopy)
	cmCache := t.TempDir()
	cm, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     cmCache,
		MoonBin:      moonBin,
		MoonHome:     moonHome,
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine failed: %v", err)
	}
	defer cm.Close()

	badSrc := "///|\n#export_name(\"skill_run\")\npub fn skill_run(_seed : Int32) -> Int32 {\n  match @tools.get_account(\"ACC-1001\") {\n    Some(acc) => acc.acount_id.length()\n    None => -1\n  }\n}\n"
	diag, err := cm.CheckAndDistill(badSrc)
	if err != nil {
		t.Fatalf("CheckAndDistill failed: %v", err)
	}
	if diag.OK || diag.ErrorCount == 0 || diag.EstimatedTokens >= 45 || !strings.Contains(diag.CompactPrompt, "account_id") {
		t.Fatalf("unexpected distilled diagnostics: %+v", diag)
	}

	goodSrc := "///|\n#export_name(\"skill_run\")\npub fn skill_run(seed : Int32) -> Int32 {\n  match @tools.get_account(\"ACC-1001\") {\n    Some(acc) => acc.balance_cents.to_int() + seed\n    None => -1\n  }\n}\n"
	first, err := cm.RunScriptJIT(goodSrc, 7, 2_000_000)
	if err != nil || !first.OK || first.CacheHit || first.ReturnValue != 120007 {
		t.Fatalf("first RunScriptJIT failed: %+v err=%v", first, err)
	}
	warm, err := cm.RunScriptJIT(goodSrc, 19, 2_000_000)
	if err != nil || !warm.OK || !warm.CacheHit || warm.ReturnValue != 120019 {
		t.Fatalf("warm RunScriptJIT failed: %+v err=%v", warm, err)
	}
	if cm.CachedSkillCount() != 1 {
		t.Fatalf("expected CachedSkillCount=1, got %d", cm.CachedSkillCount())
	}

	// Persistent Level-2 disk cache reload without invoking moon CLI.
	cmReload, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     cmCache,
		MoonBin:      "/nonexistent/moon",
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine reload failed: %v", err)
	}
	defer cmReload.Close()
	reloaded, err := cmReload.RunScriptJIT(goodSrc, 25, 2_000_000)
	if err != nil || !reloaded.OK || !reloaded.CacheHit || reloaded.ReturnValue != 120025 {
		t.Fatalf("disk-cache reload RunScriptJIT failed: %+v err=%v", reloaded, err)
	}

	// CodeMode runtime trap returns OK=false and TrapKind="OutOfFuel" gracefully.
	loopSrc := "///|\n#export_name(\"skill_run\")\npub fn skill_run(_seed : Int32) -> Int32 {\n  let mut x : Int32 = 0\n  while true {\n    x = x + 1\n  }\n  x\n}\n"
	loopRes, err := cm.RunScriptJIT(loopSrc, 0, 15_000)
	if err != nil || loopRes.OK || loopRes.TrapKind == nil || *loopRes.TrapKind != "OutOfFuel" {
		t.Fatalf("expected graceful OutOfFuel trap from RunScriptJIT, got %+v err=%v", loopRes, err)
	}

	// Nil slices across Go batch APIs return empty results cleanly without native errors.
	if res, err := rPool.StepBatch(nil, nil, true, 0); err != nil || len(res) != 0 {
		t.Fatalf("expected empty StepBatch(nil, nil), got %+v err=%v", res, err)
	}
	if hs, err := rPool.StateHashBatch(nil); err != nil || len(hs) != 0 {
		t.Fatalf("expected empty StateHashBatch(nil), got %+v err=%v", hs, err)
	}
	if evs, err := rPool.EvaluateBatch(nil); err != nil || len(evs) != 0 {
		t.Fatalf("expected empty EvaluateBatch(nil), got %+v err=%v", evs, err)
	}
	if n, err := rPool.RemoveEnvs(nil); err != nil || n != 0 {
		t.Fatalf("expected 0 RemoveEnvs(nil), got %d err=%v", n, err)
	}
	if err := cm.RegisterSymbols(nil); err != nil {
		t.Fatalf("RegisterSymbols(nil) failed: %v", err)
	}

	// MsgPack codec end-to-end via Go CGO pool.
	mpPool, err := NewPool(PoolConfig{
		WasmPath:   wasmPath,
		CacheDir:   t.TempDir(),
		NumWorkers: 2,
		Codec:      "msgpack",
	})
	if err != nil {
		t.Fatalf("NewPool msgpack failed: %v", err)
	}
	defer mpPool.Close()
	mpEnvs, err := mpPool.CreateEnvs(1, 13, "{}")
	if err != nil {
		t.Fatalf("msgpack CreateEnvs failed: %v", err)
	}
	mpOut, err := mpPool.StepTransactional(mpEnvs[0], `{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`, 0)
	if err != nil || mpOut.Status != 0 || !strings.Contains(mpOut.ResponseJSON, `"verified":true`) {
		t.Fatalf("msgpack StepTransactional failed: %+v err=%v", mpOut, err)
	}

	// Reject non-positive config integers and mismatched ResetBatch slice lengths.
	if _, err := NewPool(PoolConfig{
		WasmPath:       wasmPath,
		CacheDir:       t.TempDir(),
		MaxMemoryBytes: -1,
	}); err == nil {
		t.Fatalf("expected error for negative MaxMemoryBytes")
	}
	if _, err := mpPool.ResetBatch(mpEnvs, []uint64{1, 2}, []string{"{}"}); err == nil {
		t.Fatalf("expected error for mismatched ResetBatch seeds length")
	}
	if defMBTI, err := ExportSkillMBTI(skillDir, ""); err != nil || !strings.Contains(defMBTI.MBTI, `package "songbox/skill"`) {
		t.Fatalf("expected default package songbox/skill for empty pkgName, got %+v err=%v", defMBTI, err)
	}
	if defSchema, err := SchemaToMBTI("", `[]`); err != nil || !strings.Contains(defSchema.MBTI, `package "songbox/skill"`) {
		t.Fatalf("expected default package songbox/skill for empty SchemaToMBTI pkgName, got %+v err=%v", defSchema, err)
	}
	zero := uint64(0)
	zPool, err := NewPool(PoolConfig{
		WasmPath:             wasmPath,
		CacheDir:             t.TempDir(),
		NumWorkers:           2,
		MaxTrajectoryRecords: &zero,
	})
	if err != nil {
		t.Fatalf("NewPool with MaxTrajectoryRecords=0 failed: %v", err)
	}
	defer zPool.Close()
	if _, err := zPool.ResetBatch(nil, []uint64{1}, nil); err == nil {
		t.Fatalf("expected error for ResetBatch(nil, [1], nil)")
	}
	var wg sync.WaitGroup
	errCh := make(chan string, 16)
	for i := 0; i < 16; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, e := zPool.Snapshot(999999)
			if e == nil {
				errCh <- "missing error"
				return
			}
			if !strings.Contains(e.Error(), "999999") {
				errCh <- e.Error()
			}
		}()
	}
	wg.Wait()
	close(errCh)
	for msg := range errCh {
		t.Fatalf("concurrent lastError mismatch: %s", msg)
	}
	mpPool.Close()
	if _, err := mpPool.CreateEnvs(1, 1, "{}"); err == nil {
		t.Fatalf("expected error calling CreateEnvs on closed Pool")
	}

	// Round 5: reject unknown guest_init keys, truncated trailing-comma JSON, and inline/quoted SKILL.md caps.
	if _, err := zPool.CreateEnvs(1, 1, `{"scenari0":"high_risk_aml"}`); err == nil {
		t.Fatalf("expected error for unknown guest_init key")
	}
	zEnvs, err := zPool.CreateEnvs(1, 9, "{}")
	if err != nil {
		t.Fatalf("zPool CreateEnvs failed: %v", err)
	}
	truncOut, err := zPool.StepTransactional(zEnvs[0], `{"action":"lookup_customer","user_id":"USR-1001",`, 0)
	if err != nil || truncOut.Status != 3 {
		t.Fatalf("expected Status=3 for truncated trailing-comma JSON, got %+v err=%v", truncOut, err)
	}
	inlineDir := t.TempDir()
	inlineSkill := "---\nname: \"inline-skill\"\nversion: '1.2.3'\ndescription: \"Desc --- still frontmatter\"\ncapabilities: [clock, \"rng\"]\n---\n\n## Tools\n- `lookup_customer`: `{\"user_id\": string}` — Lookup\n"
	if err := os.WriteFile(filepath.Join(inlineDir, "SKILL.md"), []byte(inlineSkill), 0644); err != nil {
		t.Fatalf("write inline SKILL.md failed: %v", err)
	}
	iPool, err := NewPool(PoolConfig{
		WasmPath:   wasmPath,
		CacheDir:   t.TempDir(),
		NumWorkers: 2,
		SkillDir:   inlineDir,
	})
	if err != nil {
		t.Fatalf("NewPool with inline SKILL.md failed: %v", err)
	}
	defer iPool.Close()
	if _, err := ExportMCPTools(inlineDir); err != nil {
		t.Fatalf("ExportMCPTools inline failed: %v", err)
	}

	// Round 6: SchemaToMBTI parameter deduplication and MCP batch notification with invalid params.
	dedupContract, err := SchemaToMBTI("songbox/r6", `[{"name":"lookup","description":"Lookup","input_schema":{"type":"object","properties":{"user-id":{"type":"string"},"user_id":{"type":"string"}},"required":["user-id","user_id"]},"returns":"String"}]`)
	if err != nil {
		t.Fatalf("SchemaToMBTI dedup failed: %v", err)
	}
	if !strings.Contains(dedupContract.MBTI, "user_id: String") || !strings.Contains(dedupContract.MBTI, "user_id_2: String") {
		t.Fatalf("expected deduplicated user_id and user_id_2 in MBTI, got: %s", dedupContract.MBTI)
	}
	notifBatchRaw, err := iPool.HandleMCPRPC(
		inlineDir,
		zEnvs[0],
		`[{"jsonrpc":"2.0","method":"notifications/progress","params":"bad"},{"jsonrpc":"2.0","id":11,"method":"ping"}]`,
		0,
	)
	if err != nil {
		t.Fatalf("HandleMCPRPC round6 batch failed: %v", err)
	}
	var notifBatch []map[string]any
	if err := json.Unmarshal([]byte(notifBatchRaw), &notifBatch); err != nil || len(notifBatch) != 1 || int(notifBatch[0]["id"].(float64)) != 11 {
		t.Fatalf("expected only ping response id=11, got %s err=%v", notifBatchRaw, err)
	}

	// Round 7: 12 KB HTTP stub (> 8 KiB BUS_RESP_CAP) and real E4021 CodeMode suggestion.
	bigPool, err := NewPool(PoolConfig{
		WasmPath:   wasmPath,
		CacheDir:   t.TempDir(),
		NumWorkers: 2,
	})
	if err != nil {
		t.Fatalf("NewPool round7 failed: %v", err)
	}
	defer bigPool.Close()
	bigResp := `{"flag":"go12k","p":"` + strings.Repeat("x", 11980) + `"}`
	if err := bigPool.RegisterHTTPStub("/risk/detail", `{"tier":"gold","account_id":"ACC-1001"}`, bigResp); err != nil {
		t.Fatalf("RegisterHTTPStub 12k failed: %v", err)
	}
	bigEnvs, err := bigPool.CreateEnvs(1, 21, "{}")
	if err != nil {
		t.Fatalf("CreateEnvs round7 failed: %v", err)
	}
	if _, err := bigPool.StepTransactional(bigEnvs[0], `{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`, 0); err != nil {
		t.Fatalf("verify_kyc round7 failed: %v", err)
	}
	det12k, err := bigPool.StepTransactional(bigEnvs[0], `{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil || det12k.Status != 0 || !strings.Contains(det12k.ResponseJSON, `"go12k"`) || len(det12k.ResponseJSON) <= 12000 {
		t.Fatalf("expected full 12KB stub response, got status=%d len=%d err=%v", det12k.Status, len(det12k.ResponseJSON), err)
	}
	// Round 8: 40 KB HTTP stub (> 32 KiB OUT_BUF_CAP) delivers valid parseable JSON & full audit log.
	big40k := `{"flag":"go40k","p":"` + strings.Repeat("y", 39980) + `"}`
	if err := bigPool.RegisterHTTPStub("/risk/detail", `{"tier":"gold","account_id":"ACC-1001"}`, big40k); err != nil {
		t.Fatalf("RegisterHTTPStub 40k failed: %v", err)
	}
	det40k, err := bigPool.StepTransactional(bigEnvs[0], `{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil || det40k.Status != 0 || len(det40k.ResponseJSON) <= 40000 {
		t.Fatalf("expected full 40KB stub response, got status=%d len=%d err=%v", det40k.Status, len(det40k.ResponseJSON), err)
	}
	var parsed40k map[string]any
	if err := json.Unmarshal([]byte(det40k.ResponseJSON), &parsed40k); err != nil {
		t.Fatalf("40KB response is not valid JSON: %v", err)
	}
	rs40k := parsed40k["data"].(map[string]any)["risk_stub"].(map[string]any)
	if rs40k["flag"] != "go40k" {
		t.Fatalf("expected risk_stub.flag=go40k, got %v", rs40k["flag"])
	}
	audit40k, found, err := bigPool.ReadMemFS(bigEnvs[0], "/audit/ACC-1001.log")
	if err != nil || !found || len(audit40k) <= 40000 {
		t.Fatalf("expected 40KB audit log, got found=%v len=%d err=%v", found, len(audit40k), err)
	}
	d4021, err := cm.CheckAndDistill("///|\npub fn skill_run(_s : Int32) -> Int32 {\n  match @tools.get_acount(\"ACC-1001\") {\n    Some(a) => a.balance_cents.to_int()\n    None => 0\n  }\n}\n")
	if err != nil || d4021.OK || !strings.Contains(d4021.CompactPrompt, "get_account") {
		t.Fatalf("expected E4021 suggestion get_account, got %+v err=%v", d4021, err)
	}

	// Round 9: Go Step, Telemetry, Metrics, ExportTrajectoriesJSONL, nullable SchemaToMBTI, LSP notifications, and 40KB non-JSON stub.
	nonJSON40k := "go_plain40k:" + strings.Repeat("z", 40000)
	if err := bigPool.RegisterHTTPStub("/risk/detail", `{"tier":"gold","account_id":"ACC-1001"}`, nonJSON40k); err != nil {
		t.Fatalf("RegisterHTTPStub non-JSON 40k failed: %v", err)
	}
	stepRes, err := bigPool.Step(bigEnvs[0], `{"action":"get_account_risk_detail","args":{"account_id":"ACC-1001"}}`, 0)
	if err != nil || stepRes.Status != 0 {
		t.Fatalf("Go Step 40k non-JSON failed: status=%d err=%v", stepRes.Status, err)
	}
	var parsedNonJSON map[string]any
	if err := json.Unmarshal([]byte(stepRes.ResponseJSON), &parsedNonJSON); err != nil {
		t.Fatalf("40KB non-JSON stub response is not valid JSON: %v", err)
	}
	if got := parsedNonJSON["data"].(map[string]any)["risk_stub"]; got != nonJSON40k {
		t.Fatalf("non-JSON 40KB risk_stub mismatch len=%d", len(fmtString(got)))
	}
	tel, err := bigPool.Telemetry()
	if err != nil || tel.TotalSteps < 3 || tel.RecordedTrajectories == 0 {
		t.Fatalf("unexpected Telemetry: %+v err=%v", tel, err)
	}
	met, err := bigPool.Metrics()
	if err != nil || met.LiveEnvs == 0 || met.Telemetry.TotalSteps != tel.TotalSteps {
		t.Fatalf("unexpected Metrics: %+v err=%v", met, err)
	}
	jsonlPath := filepath.Join(t.TempDir(), "trajs.jsonl")
	written, err := bigPool.ExportTrajectoriesJSONL(jsonlPath)
	if err != nil || written != int64(tel.RecordedTrajectories) {
		t.Fatalf("ExportTrajectoriesJSONL got written=%d want=%d err=%v", written, tel.RecordedTrajectories, err)
	}
	rawJSONL, err := os.ReadFile(jsonlPath)
	if err != nil || len(rawJSONL) == 0 {
		t.Fatalf("expected non-empty JSONL file, err=%v", err)
	}
	nullContract, err := SchemaToMBTI("songbox/r9", `[{"name":"search","description":"Search","input_schema":{"type":"object","properties":{"q":{"type":["string","null"]},"limit":{"type":["integer","null"]}},"required":["q"]},"returns":"String"}]`)
	if err != nil || !strings.Contains(nullContract.MBTI, "q: String?") || !strings.Contains(nullContract.MBTI, "limit: Int64?") || strings.Contains(nullContract.MBTI, "??") {
		t.Fatalf("unexpected nullable MBTI contract: %+v err=%v", nullContract, err)
	}
	lspBatchRaw, err := iPool.HandleMCPRPC(
		inlineDir,
		zEnvs[0],
		`[{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":1}},{"jsonrpc":"2.0","method":"custom/event"},{"jsonrpc":"2.0","id":19,"method":"ping"}]`,
		0,
	)
	if err != nil {
		t.Fatalf("HandleMCPRPC round9 LSP batch failed: %v", err)
	}
	var lspBatch []map[string]any
	if err := json.Unmarshal([]byte(lspBatchRaw), &lspBatch); err != nil || len(lspBatch) != 1 || int(lspBatch[0]["id"].(float64)) != 19 {
		t.Fatalf("expected only ping response id=19, got %s err=%v", lspBatchRaw, err)
	}

	// Round 10: 36 KiB escalate_to_compliance overflow staging + outbox integrity & anyOf nullable SchemaToMBTI.
	reason36k := "go_esc \"q\"\n" + strings.Repeat("r", 36000)
	escPayload, err := json.Marshal(map[string]any{
		"action": "escalate_to_compliance",
		"args": map[string]any{
			"account_id": "ACC-1001",
			"reason":     reason36k,
		},
	})
	if err != nil {
		t.Fatalf("marshal escalate payload failed: %v", err)
	}
	_, _ = bigPool.DrainOutbox(bigEnvs[0])
	escRes, err := bigPool.StepTransactional(bigEnvs[0], string(escPayload), 10_000_000)
	if err != nil || escRes.Status != 0 {
		t.Fatalf("Go 36KB escalate failed: status=%d err=%v", escRes.Status, err)
	}
	var parsedEsc map[string]any
	if err := json.Unmarshal([]byte(escRes.ResponseJSON), &parsedEsc); err != nil {
		t.Fatalf("36KB escalate response is not valid JSON: %v", err)
	}
	if got := fmtString(parsedEsc["data"].(map[string]any)["reason"]); got != reason36k {
		t.Fatalf("36KB escalate reason mismatch: got len=%d want len=%d", len(got), len(reason36k))
	}
	escOutbox, err := bigPool.DrainOutbox(bigEnvs[0])
	if err != nil || len(escOutbox) != 1 || escOutbox[0].Topic != "compliance.escalated" {
		t.Fatalf("unexpected escalate outbox: %+v err=%v", escOutbox, err)
	}
	var obBody map[string]any
	if err := json.Unmarshal([]byte(escOutbox[0].PayloadJSON), &obBody); err != nil || fmtString(obBody["reason"]) != reason36k {
		t.Fatalf("36KB escalate outbox reason mismatch: err=%v len=%d", err, len(fmtString(obBody["reason"])))
	}
	anyOfContract, err := SchemaToMBTI("songbox/r10", `[{"name":"fetch","description":"Fetch","input_schema":{"type":"object","properties":{"q":{"anyOf":[{"type":"string"},{"type":"null"}]},"limit":{"oneOf":[{"type":"integer"},{"type":"null"}]}},"required":["q"]},"returns":"String"}]`)
	if err != nil || !strings.Contains(anyOfContract.MBTI, "q: String?") || !strings.Contains(anyOfContract.MBTI, "limit: Int64?") || strings.Contains(anyOfContract.MBTI, "??") {
		t.Fatalf("unexpected anyOf MBTI contract: %+v err=%v", anyOfContract, err)
	}
	largeInit := strings.Repeat(" ", 20000) + `{"scenario":"high_risk_aml"}`
	largeInitEnvs, err := bigPool.CreateEnvs(1, 103, largeInit)
	if err != nil || len(largeInitEnvs) != 1 {
		t.Fatalf("Go >16KB initConfigJSON CreateEnvs failed: %v %v", largeInitEnvs, err)
	}
	unk40k := `{"action":"` + strings.Repeat("u", 40000) + `"}`
	unkRes, err := bigPool.StepTransactional(largeInitEnvs[0], unk40k, 10_000_000)
	if err != nil || unkRes.Status != 3 {
		t.Fatalf("Go 40KB unknown action failed: status=%d err=%v", unkRes.Status, err)
	}
	var parsedUnk map[string]any
	if err := json.Unmarshal([]byte(unkRes.ResponseJSON), &parsedUnk); err != nil || fmtString(parsedUnk["err"]) != "PROTOCOL_ERROR" {
		t.Fatalf("40KB unknown action error must be valid JSON PROTOCOL_ERROR: %v %s", err, unkRes.ResponseJSON[:min(len(unkRes.ResponseJSON), 200)])
	}

	// Round 11: MsgPack positive fixint collision fix ("123"/"32" vs "{"/" "), StepBatchSameAction on MsgPack, and 30KB whitespace trim.
	mpPool11, err := NewPool(PoolConfig{
		WasmPath:   wasmPath,
		CacheDir:   t.TempDir(),
		NumWorkers: 2,
		Codec:      "msgpack",
	})
	if err != nil {
		t.Fatalf("NewPool msgpack r11 failed: %v", err)
	}
	defer mpPool11.Close()
	mpEnvs11, err := mpPool11.CreateEnvs(1, 111, "{}")
	if err != nil {
		t.Fatalf("mpPool11 CreateEnvs failed: %v", err)
	}
	for _, sc := range []string{"123", "32", "48"} {
		r, err := mpPool11.StepTransactional(mpEnvs11[0], sc, 0)
		if err != nil || r.Status != 3 || !strings.Contains(r.ResponseJSON, "action_must_be_object") {
			t.Fatalf("expected action_must_be_object for msgpack scalar %s, got %+v err=%v", sc, r, err)
		}
	}
	for _, bad := range []string{"{", " "} {
		r, err := mpPool11.StepTransactional(mpEnvs11[0], bad, 0)
		if err != nil || r.Status != 3 || !strings.Contains(r.ResponseJSON, "invalid_json") {
			t.Fatalf("expected invalid_json for msgpack %q, got %+v err=%v", bad, r, err)
		}
	}
	mpEnvs2, err := mpPool11.CreateEnvs(4, 120, "{}")
	if err != nil {
		t.Fatalf("mpPool11 CreateEnvs(4) failed: %v", err)
	}
	mpBC, err := mpPool11.StepBatchSameAction(mpEnvs2, `{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`, true, 0)
	if err != nil || len(mpBC) != 4 || mpBC[0].Status != 0 || mpBC[3].Status != 0 {
		t.Fatalf("mpPool11 StepBatchSameAction failed: %+v err=%v", mpBC, err)
	}
	paddedInit := strings.Repeat(" ", 15000) + `{"scenario":"high_risk_aml"}` + strings.Repeat(" ", 15000)
	wsEnvs, err := bigPool.CreateEnvs(1, 112, paddedInit)
	if err != nil || len(wsEnvs) != 1 {
		t.Fatalf("CreateEnvs paddedInit failed: %v %v", wsEnvs, err)
	}
	paddedStep := strings.Repeat(" ", 15000) + `{"action":"issue_refund","args":{"account_id":"ACC-1001","order_id":"ORD-9001","amount_cents":68000.0}}` + strings.Repeat(" ", 15000)
	wsRes, err := bigPool.StepTransactional(wsEnvs[0], paddedStep, 10_000_000)
	if err != nil || wsRes.Status != 3 || !strings.Contains(wsRes.ResponseJSON, "missing account_id, order_id, or amount_cents") {
		t.Fatalf("padded step failed: %+v err=%v", wsRes, err)
	}
	wsSnap, err := bigPool.Snapshot(wsEnvs[0])
	if err != nil {
		t.Fatalf("Snapshot wsEnvs failed: %v", err)
	}
	wsStats, err := bigPool.SnapshotStats(wsSnap)
	if err != nil || wsStats.LogicalBytes != 128*1024 || wsStats.IsCowTier || wsStats.StoredBytes >= 56*1024 {
		t.Fatalf("expected 128KB non-CoW snapshot after 30KB padded JSON, got %+v err=%v", wsStats, err)
	}

	// Round 12: Anti-jailbreak MemFS path traversal isolation & CodeMode MaxScriptBytes guard.
	if ok, err := bigPool.WriteMemFS(wsEnvs[0], "../../../../etc/passwd", []byte("go-guest-only")); err != nil || !ok {
		t.Fatalf("WriteMemFS path traversal failed: ok=%v err=%v", ok, err)
	}
	if data, found, err := bigPool.ReadMemFS(wsEnvs[0], "../../../../etc/passwd"); err != nil || !found || string(data) != "go-guest-only" {
		t.Fatalf("ReadMemFS path traversal failed: data=%q found=%v err=%v", string(data), found, err)
	}
	if etcBytes, err := os.ReadFile("/etc/passwd"); err == nil && string(etcBytes) == "go-guest-only" {
		t.Fatalf("host /etc/passwd was modified!")
	}
	cmSec, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir:     wsCopy,
		CacheDir:         t.TempDir(),
		MoonBin:          moonBin,
		MoonHome:         moonHome,
		MaxScriptBytes:   256,
		CompileTimeoutMs: 5000,
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine security limits failed: %v", err)
	}
	defer cmSec.Close()
	overRes, err := cmSec.RunScriptJIT(strings.Repeat("a", 512), 0, 100_000)
	if err != nil || overRes.OK || overRes.TrapKind == nil || *overRes.TrapKind != "ScriptTooLarge" {
		t.Fatalf("expected ScriptTooLarge rejection, got %+v err=%v", overRes, err)
	}

	// Round 13: Harbor ATIF-v1.6 trajectory export (single + forked + JSONL).
	atifEnvIDs, err := bigPool.CreateEnvs(1, 130, `{"scenario":"high_risk_aml"}`)
	if err != nil || len(atifEnvIDs) != 1 {
		t.Fatalf("CreateEnvs for ATIF failed: %v", err)
	}
	if _, err := bigPool.StepTransactional(atifEnvIDs[0], `{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`, 0); err != nil {
		t.Fatalf("ATIF step failed: %v", err)
	}
	atifSnap, err := bigPool.Snapshot(atifEnvIDs[0])
	if err != nil {
		t.Fatalf("ATIF snapshot failed: %v", err)
	}
	atifFork, err := bigPool.Fork(atifSnap, nil)
	if err != nil {
		t.Fatalf("ATIF fork failed: %v", err)
	}
	if _, err := bigPool.StepTransactional(atifFork, `{"action":"verify_kyc","args":{"user_id":"USR-1001"}}`, 0); err != nil {
		t.Fatalf("ATIF fork step failed: %v", err)
	}
	if _, err := bigPool.Evaluate(atifFork); err != nil {
		t.Fatalf("ATIF evaluate failed: %v", err)
	}
	atifDoc, err := bigPool.ExportATIF(atifFork, &AtifExportOptions{
		AgentName: "go-agent",
		ModelName: "go-model",
	})
	if err != nil {
		t.Fatalf("ExportATIF failed: %v", err)
	}
	if atifDoc.SchemaVersion != AtifSchemaVersion || len(atifDoc.Steps) != 3 {
		t.Fatalf("unexpected ATIF doc: version=%q steps=%d", atifDoc.SchemaVersion, len(atifDoc.Steps))
	}
	if atifDoc.Steps[2].ToolCalls[0].FunctionName != "verify_kyc" {
		t.Fatalf("unexpected ATIF step 3 tool call: %+v", atifDoc.Steps[2].ToolCalls)
	}
	// Round 16: verify nested `args` are unwrapped cleanly into ToolCall.Arguments.
	if atifDoc.Steps[2].ToolCalls[0].Arguments["user_id"] != "USR-1001" {
		t.Fatalf("expected unwrapped user_id=USR-1001, got %+v", atifDoc.Steps[2].ToolCalls[0].Arguments)
	}
	// Round 16: ExportATIFBatch & SaveATIF Go parity.
	atifBatch, err := bigPool.ExportATIFBatch([]uint64{atifEnvIDs[0], atifFork}, &AtifExportOptions{AgentName: "go-batch"})
	if err != nil || len(atifBatch) != 2 || atifBatch[0].Agent.Name != "go-batch" || atifBatch[1].Agent.Name != "go-batch" {
		t.Fatalf("ExportATIFBatch failed: len=%d err=%v", len(atifBatch), err)
	}
	atifSingleFile := filepath.Join(t.TempDir(), "single.atif.json")
	savedSteps, err := bigPool.SaveATIF(atifFork, atifSingleFile, &AtifExportOptions{AgentName: "go-save"})
	if err != nil || savedSteps != 3 {
		t.Fatalf("SaveATIF failed: steps=%d err=%v", savedSteps, err)
	}
	savedBytes, err := os.ReadFile(atifSingleFile)
	if err != nil || !strings.Contains(string(savedBytes), `"go-save"`) {
		t.Fatalf("unexpected SaveATIF file output: err=%v len=%d", err, len(savedBytes))
	}
	if atifDoc.FinalMetrics == nil || atifDoc.FinalMetrics.Extra == nil || atifDoc.FinalMetrics.Extra["eval_score"] == nil {
		t.Fatalf("expected eval_score in ATIF final_metrics.extra, got %+v", atifDoc.FinalMetrics)
	}
	atifJSONL := filepath.Join(t.TempDir(), "go.atif.jsonl")
	writtenATIF, err := bigPool.ExportATIFJSONL([]uint64{atifEnvIDs[0], atifFork}, atifJSONL, &AtifExportOptions{AgentName: "go-agent"})
	if err != nil || writtenATIF != 2 {
		t.Fatalf("ExportATIFJSONL failed: written=%d err=%v", writtenATIF, err)
	}
	atifBytes, err := os.ReadFile(atifJSONL)
	if err != nil || len(strings.Split(strings.TrimSpace(string(atifBytes)), "\n")) != 2 {
		t.Fatalf("unexpected ATIF JSONL output: err=%v content=%q", err, string(atifBytes))
	}

	// Round 14: Declarative YAML -> MoonBit Wasm builder from Go SDK.
	yamlPath := filepath.Join("..", "..", "examples", "ecommerce_refund_env.yaml")
	yamlBytes, err := os.ReadFile(yamlPath)
	if err != nil {
		t.Fatalf("read example yaml failed: %v", err)
	}
	// Round 15: ParseYAMLToJSON and RenderEnvSources Go parity.
	parsedJSON, err := ParseYAMLToJSON(string(yamlBytes))
	if err != nil || !strings.Contains(parsedJSON, `"ecommerce-refund-env"`) {
		t.Fatalf("ParseYAMLToJSON failed: json=%q err=%v", parsedJSON, err)
	}
	renderedSrc, err := RenderEnvSources(string(yamlBytes))
	if err != nil || !strings.Contains(renderedSrc.EnvCoreMBT, "write_canonical_to_mem") || !strings.Contains(renderedSrc.SkillMD, "ecommerce-refund-env") {
		t.Fatalf("RenderEnvSources failed: err=%v skillLen=%d", err, len(renderedSrc.SkillMD))
	}
	builtDir := t.TempDir()
	builtWasm := filepath.Join(builtDir, "ecom.wasm")
	builtSkill := filepath.Join(builtDir, "skill")
	art, err := BuildEnvWasm(string(yamlBytes), BuildEnvOptions{
		OutputWasmPath: builtWasm,
		CacheDir:       filepath.Join(builtDir, "bcache"),
		SkillDir:       builtSkill,
		MoonBin:        moonBin,
		MoonHome:       moonHome,
	})
	if err != nil || art.WasmBytesLen == 0 {
		t.Fatalf("BuildEnvWasm failed: art=%+v err=%v", art, err)
	}
	ecomPool, err := NewPool(PoolConfig{
		WasmPath:          art.WasmPath,
		CacheDir:          filepath.Join(builtDir, "pcache"),
		SkillDir:          builtSkill,
		NumWorkers:        2,
		DefaultFuelBudget: 2_000_000,
	})
	if err != nil {
		t.Fatalf("NewPool for built wasm failed: %v", err)
	}
	defer ecomPool.Close()
	ecomEnvs, err := ecomPool.CreateEnvs(1, 140, `{"scenario":"standard_refund"}`)
	if err != nil || len(ecomEnvs) != 1 {
		t.Fatalf("CreateEnvs for built wasm failed: %v", err)
	}
	for _, act := range []string{
		`{"action":"verify_identity","args":{"user_id":"USR-1","pin":"2468"}}`,
		`{"action":"issue_refund","args":{"order_id":"ORD-100","amount_cents":12000}}`,
		`{"action":"submit_ticket","args":{"claimed_refund_cents":12000}}`,
	} {
		if _, err := ecomPool.StepTransactional(ecomEnvs[0], act, 0); err != nil {
			t.Fatalf("ecom step failed (%s): %v", act, err)
		}
	}
	eSnap, err := ecomPool.Snapshot(ecomEnvs[0])
	if err != nil {
		t.Fatalf("ecom snapshot failed: %v", err)
	}
	eFork, err := ecomPool.Fork(eSnap, nil)
	if err != nil {
		t.Fatalf("ecom fork failed: %v", err)
	}
	evEcom, err := ecomPool.Evaluate(eFork)
	if err != nil || !evEcom.HardGatePassed || evEcom.Score != 1.0 {
		t.Fatalf("expected built env pass (score=1.0), got %+v err=%v", evEcom, err)
	}

	// Round 17: ImportSnapshot preserves inferred StepIdx & CodeMode auto-discovers moon toolchain.
	snapCfgPool, err := NewPool(PoolConfig{
		WasmPath:          wasmPath,
		CacheDir:          filepath.Join(builtDir, "r17_pcache"),
		NumWorkers:        1,
		BaseClockMs:       1_700_000_000_000,
		ClockStepDeltaMs:  1_000,
		DefaultFuelBudget: 2_000_000,
	})
	if err != nil {
		t.Fatalf("NewPool r17 failed: %v", err)
	}
	defer snapCfgPool.Close()
	r17Envs, err := snapCfgPool.CreateEnvs(1, 71, "{}")
	if err != nil {
		t.Fatalf("r17 CreateEnvs failed: %v", err)
	}
	for _, act := range []string{
		`{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`,
		`{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`,
	} {
		if _, err := snapCfgPool.StepTransactional(r17Envs[0], act, 0); err != nil {
			t.Fatalf("r17 step failed: %v", err)
		}
	}
	r17Snap, err := snapCfgPool.Snapshot(r17Envs[0])
	if err != nil {
		t.Fatalf("r17 Snapshot failed: %v", err)
	}
	r17Blob, err := snapCfgPool.ExportSnapshot(r17Snap)
	if err != nil {
		t.Fatalf("r17 ExportSnapshot failed: %v", err)
	}
	r17Imp, err := snapCfgPool.ImportSnapshot(r17Blob)
	if err != nil {
		t.Fatalf("r17 ImportSnapshot failed: %v", err)
	}
	r17Fork, err := snapCfgPool.Fork(r17Imp, nil)
	if err != nil {
		t.Fatalf("r17 Fork failed: %v", err)
	}
	if _, err := snapCfgPool.DrainTrajectories(); err != nil {
		t.Fatalf("r17 DrainTrajectories failed: %v", err)
	}
	if _, err := snapCfgPool.StepTransactional(r17Fork, `{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}`, 0); err != nil {
		t.Fatalf("r17 fork step failed: %v", err)
	}
	r17Trajs, err := snapCfgPool.DrainTrajectories()
	if err != nil || len(r17Trajs) != 1 || r17Trajs[0].StepIdx != 3 {
		t.Fatalf("expected inferred StepIdx=3 after ImportSnapshot, got %+v err=%v", r17Trajs, err)
	}
	cmAuto, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     t.TempDir(),
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine auto-discover failed: %v", err)
	}
	cmAuto.Close()

	// Round 18: StepWithOptions enforces explicit wall-clock EpochDeadlineMs from Go SDK.
	optEnvs, err := snapCfgPool.CreateEnvs(1, 180, "{}")
	if err != nil || len(optEnvs) != 1 {
		t.Fatalf("r18 CreateEnvs failed: %v", err)
	}
	optOut, err := snapCfgPool.StepWithOptions(
		optEnvs[0],
		`{"action":"__test_infinite_loop","args":{}}`,
		StepOptions{
			Transactional:   true,
			FuelBudget:      5_000_000_000,
			EpochDeadlineMs: 15,
		},
	)
	if err != nil {
		t.Fatalf("StepWithOptions failed: %v", err)
	}
	if optOut.TrapKind == nil || *optOut.TrapKind != "EpochTimeout" || !optOut.RolledBack {
		t.Fatalf("expected EpochTimeout + RolledBack, got %+v", optOut)
	}

	// Round 19: StepBatchWithOptions and StepBatchSameActionWithOptions enforce EpochDeadlineMs.
	batchOpts := StepOptions{
		Transactional:   true,
		FuelBudget:      5_000_000_000,
		EpochDeadlineMs: 15,
	}
	r19Envs, err := snapCfgPool.CreateEnvs(2, 190, "{}")
	if err != nil || len(r19Envs) != 2 {
		t.Fatalf("r19 CreateEnvs failed: %v", err)
	}
	loopAct := `{"action":"__test_infinite_loop","args":{}}`
	bOuts, err := snapCfgPool.StepBatchWithOptions(r19Envs, []string{loopAct, loopAct}, batchOpts)
	if err != nil || len(bOuts) != 2 {
		t.Fatalf("StepBatchWithOptions failed: %v (%+v)", err, bOuts)
	}
	for i, o := range bOuts {
		if o.TrapKind == nil || *o.TrapKind != "EpochTimeout" || !o.RolledBack {
			t.Fatalf("StepBatchWithOptions[%d] expected EpochTimeout + RolledBack, got %+v", i, o)
		}
	}
	sOuts, err := snapCfgPool.StepBatchSameActionWithOptions(r19Envs, loopAct, batchOpts)
	if err != nil || len(sOuts) != 2 {
		t.Fatalf("StepBatchSameActionWithOptions failed: %v (%+v)", err, sOuts)
	}
	for i, o := range sOuts {
		if o.TrapKind == nil || *o.TrapKind != "EpochTimeout" || !o.RolledBack {
			t.Fatalf("StepBatchSameActionWithOptions[%d] expected EpochTimeout + RolledBack, got %+v", i, o)
		}
	}

	// Round 20: HandleMCPRPCWithOptions enforces wall-clock EpochDeadlineMs and reports meta.trap_kind.
	r20SkillDir := t.TempDir()
	r20SkillMD := "---\nname: r20-loop\nversion: 0.1.0\ncapabilities: [clock]\n---\n\n## Tools\n\n- `__test_infinite_loop`: `{\"type\":\"object\",\"properties\":{}}` — Infinite loop test\n"
	if err := os.WriteFile(filepath.Join(r20SkillDir, "SKILL.md"), []byte(r20SkillMD), 0o600); err != nil {
		t.Fatalf("write r20 SKILL.md failed: %v", err)
	}
	mcpRespRaw, err := snapCfgPool.HandleMCPRPCWithOptions(
		r20SkillDir,
		r19Envs[0],
		`{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"__test_infinite_loop","arguments":{}}}`,
		batchOpts,
	)
	if err != nil {
		t.Fatalf("HandleMCPRPCWithOptions failed: %v", err)
	}
	var mcpResp struct {
		Result struct {
			IsError bool `json:"isError"`
			Meta    struct {
				RolledBack bool    `json:"rolled_back"`
				TrapKind   *string `json:"trap_kind"`
			} `json:"meta"`
		} `json:"result"`
	}
	if err := json.Unmarshal([]byte(mcpRespRaw), &mcpResp); err != nil {
		t.Fatalf("unmarshal mcp response failed: %v raw=%s", err, mcpRespRaw)
	}
	if !mcpResp.Result.IsError || !mcpResp.Result.Meta.RolledBack || mcpResp.Result.Meta.TrapKind == nil || *mcpResp.Result.Meta.TrapKind != "EpochTimeout" {
		t.Fatalf("expected MCP EpochTimeout + rolled_back, got %s", mcpRespRaw)
	}

	// Round 21: CodeModeEngine.RunScriptJITWithOptions enforces per-call EpochDeadlineMs.
	cmR21, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     t.TempDir(),
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine r21 failed: %v", err)
	}
	defer cmR21.Close()
	loopRes, err = cmR21.RunScriptJITWithOptions(
		"///|\n#export_name(\"skill_run\")\npub fn skill_run(x : Int32) -> Int32 {\n  let mut v = x\n  while (v & 1) == (v & 1) {\n    v = v + 1\n  }\n  v\n}\n",
		0,
		5_000_000_000,
		20,
	)
	if err != nil {
		t.Fatalf("RunScriptJITWithOptions failed: %v", err)
	}
	if loopRes.OK || loopRes.TrapKind == nil || *loopRes.TrapKind != "EpochTimeout" {
		t.Fatalf("expected CodeMode EpochTimeout, got %+v", loopRes)
	}

	// Round 22: BaseClockMsPtr / ClockStepDeltaMsPtr preserve explicit zero values across JSON marshaling.
	zeroPool, err := NewPool(PoolConfig{
		WasmPath:            wasmPath,
		CacheDir:            t.TempDir(),
		NumWorkers:          1,
		BaseClockMsPtr:      Uint64Ptr(0),
		ClockStepDeltaMsPtr: Uint64Ptr(0),
		AllowClock:          BoolPtr(true),
		AllowOutbox:         BoolPtr(true),
	})
	if err != nil {
		t.Fatalf("NewPool zero clock failed: %v", err)
	}
	defer zeroPool.Close()
	zClockEnvs, err := zeroPool.CreateEnvs(1, 220, "{}")
	if err != nil || len(zClockEnvs) != 1 {
		t.Fatalf("zero clock CreateEnvs failed: %v", err)
	}
	for i := 0; i < 2; i++ {
		so, err := zeroPool.StepTransactional(zClockEnvs[0], `{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`, 0)
		if err != nil || so.Status != 0 {
			t.Fatalf("zero clock step %d failed: %v %+v", i, err, so)
		}
		var resp map[string]any
		if err := json.Unmarshal([]byte(so.ResponseJSON), &resp); err != nil {
			t.Fatalf("unmarshal zero clock resp failed: %v", err)
		}
		if cm, ok := resp["clock_ms"].(float64); !ok || cm != 0 {
			t.Fatalf("expected frozen clock_ms=0 on step %d, got %v (%s)", i, resp["clock_ms"], so.ResponseJSON)
		}
	}
	if _, err := zeroPool.StepTransactional(zClockEnvs[0], `{"action":"verify_kyc","args":{"user_id":"USR-1001","kyc_pin":"4829"}}`, 0); err != nil {
		t.Fatalf("zero clock verify_kyc failed: %v", err)
	}
	if _, err := zeroPool.StepTransactional(zClockEnvs[0], `{"action":"run_aml_risk_scan","args":{"account_id":"ACC-1001"}}`, 0); err != nil {
		t.Fatalf("zero clock run_aml_risk_scan failed: %v", err)
	}
	if _, err := zeroPool.StepTransactional(zClockEnvs[0], `{"action":"unfreeze_account","args":{"account_id":"ACC-1001"}}`, 0); err != nil {
		t.Fatalf("zero clock unfreeze_account failed: %v", err)
	}
	zEvs, err := zeroPool.DrainOutbox(zClockEnvs[0])
	if err != nil || len(zEvs) != 1 || zEvs[0].LogicalTsMs != 0 {
		t.Fatalf("expected outbox LogicalTsMs=0, got %+v err=%v", zEvs, err)
	}

	// Round 23: CheckAndDistill succeeds offline on a cached skill without a moon binary.
	r23Cache := t.TempDir()
	r23Src := "///|\n#export_name(\"skill_run\")\npub fn skill_run(x : Int32) -> Int32 {\n  x + 7\n}\n"
	cmR23Build, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     r23Cache,
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine r23 build failed: %v", err)
	}
	resR23, err := cmR23Build.RunScriptJIT(r23Src, 5, 100_000)
	cmR23Build.Close()
	if err != nil || !resR23.OK || resR23.ReturnValue != 12 {
		t.Fatalf("r23 compile failed: %+v err=%v", resR23, err)
	}
	cmR23Offline, err := NewCodeModeEngine(CodeModeConfig{
		WorkspaceDir: wsCopy,
		CacheDir:     r23Cache,
		MoonBin:      "/nonexistent/moon_binary",
	})
	if err != nil {
		t.Fatalf("NewCodeModeEngine r23 offline failed: %v", err)
	}
	defer cmR23Offline.Close()
	diagR23, err := cmR23Offline.CheckAndDistill(r23Src)
	if err != nil || !diagR23.OK || diagR23.CheckLatencyMs != 0 {
		t.Fatalf("expected offline CheckAndDistill cache hit, got %+v err=%v", diagR23, err)
	}

	// Round 25: Nil receiver safety and concurrent Close() synchronization without races or panics.
	(*Pool)(nil).Close()
	(*CodeModeEngine)(nil).Close()
	if _, err := (*Pool)(nil).Metrics(); err == nil {
		t.Fatalf("expected error from nil Pool.Metrics")
	}
	racePool, err := NewPool(PoolConfig{
		WasmPath:          wasmPath,
		CacheDir:          t.TempDir(),
		NumWorkers:        2,
		DefaultFuelBudget: 2_000_000,
	})
	if err != nil {
		t.Fatalf("NewPool racePool failed: %v", err)
	}
	raceEnvs, err := racePool.CreateEnvs(1, 250, "{}")
	if err != nil || len(raceEnvs) != 1 {
		t.Fatalf("racePool CreateEnvs failed: %v %v", raceEnvs, err)
	}
	var closeWG sync.WaitGroup
	for i := 0; i < 4; i++ {
		closeWG.Add(1)
		go func() {
			defer closeWG.Done()
			for j := 0; j < 20; j++ {
				_, _ = racePool.StepTransactional(raceEnvs[0], `{"action":"lookup_customer","args":{"user_id":"USR-1001"}}`, 0)
				_, _ = racePool.StateHash(raceEnvs[0])
				_, _ = racePool.Metrics()
			}
		}()
	}
	for i := 0; i < 4; i++ {
		closeWG.Add(1)
		go func() {
			defer closeWG.Done()
			racePool.Close()
		}()
	}
	closeWG.Wait()
	if _, err := racePool.StateHash(raceEnvs[0]); err == nil || !strings.Contains(err.Error(), "closed or nil") {
		t.Fatalf("expected closed or nil error after concurrent Close, got %v", err)
	}
}

func fmtString(v any) string {
	s, _ := v.(string)
	return s
}
