#!/usr/bin/env python3
"""Compare reference and nano-harness conformance reports."""

import json
import sys


def load(path: str) -> dict:
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def normalize_case(case: dict) -> dict:
    final = json.loads(json.dumps(case.get("final") or {}))
    if isinstance(final.get("nums"), list):
        final["nums"] = sorted(final["nums"])
    if case.get("name") == "parallel" and isinstance(final.get("log"), list):
        head = sorted(item for item in final["log"] if item != "join")
        tail = ["join"] if "join" in final["log"] else []
        final["log"] = head + tail
    steps = [sorted(step) for step in case.get("steps") or []]
    normalized = {
        "final": final,
        "steps": steps,
        "interrupts": case.get("interrupts") or [],
    }
    if "stream" in case:
        normalized["stream"] = case["stream"]
    return normalized


def main() -> int:
    if len(sys.argv) != 3:
        print("usage: compare.py REFERENCE.json OURS.json", file=sys.stderr)
        return 2
    reference = load(sys.argv[1])
    ours = load(sys.argv[2])
    print(f"reference: {reference.get('library')} {reference.get('version')}")
    print(f"ours: {ours.get('library')} {ours.get('version')}")
    ref_cases = {case["name"]: case for case in reference["cases"]}
    our_cases = {case["name"]: case for case in ours["cases"]}
    names = sorted(set(ref_cases) | set(our_cases))
    failed = False
    for name in names:
        left = ref_cases.get(name)
        right = our_cases.get(name)
        if left is None or right is None:
            print(f"FAIL {name}: missing from one side")
            failed = True
            continue
        if left.get("known_difference") or right.get("known_difference"):
            reason = left.get("known_difference")
            issue = left.get("issue")
            if reason != right.get("known_difference") or issue != right.get("issue"):
                print(f"FAIL {name}: known-difference metadata does not match")
                failed = True
                continue
            if not reason or not issue:
                print(f"FAIL {name}: known difference needs a reason and an issue")
                failed = True
                continue
            if left.get("ignore") != right.get("ignore"):
                print(f"FAIL {name}: ignore lists do not match")
                failed = True
                continue
            ignore = set(left.get("ignore") or [])
            left_norm = normalize_case(left)
            right_norm = normalize_case(right)
            for key in ignore:
                left_norm.pop(key, None)
                right_norm.pop(key, None)
            if left_norm != right_norm:
                print(f"FAIL {name}: differs outside the ignored fields {sorted(ignore)}")
                print("  reference:", json.dumps(left_norm, ensure_ascii=False))
                print("  ours:     ", json.dumps(right_norm, ensure_ascii=False))
                failed = True
                continue
            print(f"KNOWN {name}: {reason} ({issue})")
            continue
        if normalize_case(left) != normalize_case(right):
            print(f"FAIL {name}")
            print("  reference:", json.dumps(normalize_case(left), ensure_ascii=False))
            print("  ours:     ", json.dumps(normalize_case(right), ensure_ascii=False))
            failed = True
            continue
        print(f"OK   {name}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
