#!/usr/bin/env python3
"""Minimal owner provider for `workmux cleanup`.

Claims every process that runs in a systemd scope named `myrunner-*.scope`.
Copy it, change how processes are recognised, then run:

    workmux provider check --command /path/to/your-provider
"""

import json
import sys


def main() -> None:
    request = json.load(sys.stdin)
    # Fail on anything unknown, so that workmux never acts on a wrong answer.
    if request["protocol"] != 1 or request["verb"] != "list":
        sys.exit("only protocol 1 and the verb 'list' are supported")

    owners: dict[str, dict] = {}
    for process in request["processes"]:
        unit = process["unit"] or ""
        if not (unit.startswith("myrunner-") and unit.endswith(".scope")):
            continue
        owner = owners.setdefault(
            unit,
            # Ask your tool for the real state. When in doubt, say "unknown".
            {"id": unit, "label": f"My runner {unit}", "state": "unknown", "pids": []},
        )
        owner["pids"].append(process["pid"])

    json.dump({"protocol": 1, "owners": list(owners.values())}, sys.stdout)


main()
