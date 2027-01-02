from __future__ import annotations

import argparse
import sys
from typing import Optional, Sequence

from .builder import configure_build_parser, run_build_from_args
from .eval import load_and_format_replay, run_eval_to_dir


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m songbox",
        description="SongBox: forkable Wasm business-workflow evaluation & RLVR environment engine.",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    ev = sub.add_parser("eval", help="Run deterministic business evaluation and fork comparison")
    ev.add_argument("--env", default="finrisk", help="Built-in env ('finrisk' or 'ecommerce') or path to .wasm/.yaml/.json")
    ev.add_argument("--cases", default=None, help="Optional YAML/JSON file containing declarative eval_cases / fork_experiment")
    ev.add_argument("--policy", default="scripted", help="Policy mode (offline v0.1 supports 'scripted')")
    ev.add_argument("--seed", type=int, default=42, help="Deterministic base seed")
    ev.add_argument("--suite", choices=("all", "selfcheck", "fork"), default="all", help="Evaluation suite to run")
    ev.add_argument("--out", required=True, help="Output directory for summary.json, cases.jsonl, fork_comparison.json, and ATIF")
    ev.add_argument("--cache-dir", default=None, help="Optional writable cache directory for compiled .cwasm")
    ev.add_argument("--show-secrets", action="store_true", help="Disable default PIN/OTP/token redaction in saved outputs")

    rp = sub.add_parser("replay", help="Inspect saved offline evaluation records (view-only)")
    rp.add_argument("--run", required=True, help="Run directory created by `python -m songbox eval`")
    rp.add_argument("--failed", action="store_true", help="Show only failed business cases plus fork comparison")
    rp.add_argument("--case", default=None, dest="case_id", help="Show one specific case_id")
    rp.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON output")

    bd = sub.add_parser("build", help="Compile a declarative YAML/JSON spec to native MoonBit .wasm")
    configure_build_parser(bd)

    raw_argv = list(sys.argv[1:] if argv is None else argv)
    if len(raw_argv) >= 2 and raw_argv[0] == "build" and raw_argv[1] == "build":
        raw_argv = ["build"] + raw_argv[2:]
    args = parser.parse_args(raw_argv)
    if args.command == "eval":
        summary = run_eval_to_dir(
            args.out,
            env=args.env,
            cases_path=args.cases,
            policy=args.policy,
            seed=args.seed,
            suite=args.suite,
            redact=not args.show_secrets,
            cache_dir=args.cache_dir,
        )
        indep = summary.get("independent_runs")
        fork = summary.get("fork_experiments")
        print(f"Saved evaluation run to {args.out}")
        if indep is not None:
            print(
                f"Self-check: {indep['selfcheck_passed_count']}/{indep['selfcheck_total']} matched "
                f"(business passed: {indep['business_passed_count']}/{indep['total_cases']}; diagnostic only)"
            )
        if fork is not None:
            rule_label = fork.get("branch_b_expected_rule_id") or "R2"
            print(
                f"Fork check: parent_unchanged={fork['parent_unchanged']}, "
                f"branch_b_failed_{rule_label.lower()}={fork['branch_b_failed_r2']}, "
                f"replay_c_matches_a={fork['replay_c_matches_a']}, "
                f"otp_sequence_identical={fork['otp_sequence_identical']}"
            )
        return 0

    if args.command == "replay":
        sys.stdout.write(
            load_and_format_replay(
                args.run,
                failed_only=args.failed,
                case_id=args.case_id,
                as_json=args.as_json,
            )
        )
        return 0

    if args.command == "build":
        return run_build_from_args(args)

    return 1


if __name__ == "__main__":
    sys.exit(main())
