"""Compare complete host observations using the A03 comparison protocol."""

import argparse
import json
from pathlib import Path


SCENARIOS = {"normal", "startup_failure", "missing_dependency"}


def normalize(observation):
    plugins = observation["plugins"]
    if not plugins:
        raise ValueError("plugin inventory is empty")
    normalized = {
        plugin: {key: sorted(set(spec[key])) for key in ("requires", "provides")}
        for plugin, spec in plugins.items()
    }
    providers = {}
    for plugin, spec in normalized.items():
        for service in spec["provides"]:
            providers.setdefault(service, set()).add(plugin)
    routes = [tuple(route) for route in observation["routes"]]
    if not routes or len(routes) != len(set(routes)) or any(
        len(route) != 2 or route[0] != route[0].upper() or not route[1].startswith("/")
        for route in routes
    ):
        raise ValueError("invalid or duplicate routes")
    scenarios = observation["scenarios"]
    if set(scenarios) != SCENARIOS:
        raise ValueError("missing or unexpected lifecycle scenarios")
    for name, result in scenarios.items():
        terminal = result["terminal"]
        error = result["error"]
        if not isinstance(terminal, str) or not terminal.strip():
            raise ValueError(f"{name}: missing terminal state")
        if name == "normal":
            if error is not None:
                raise ValueError("normal: expected a successful observation")
        elif not isinstance(error, str) or not error.strip():
            raise ValueError(f"{name}: missing error category")
    normal = scenarios["normal"]
    for phase in ("mount", "ready", "retire"):
        order = normal[phase]
        if len(order) != len(plugins) or set(order) != set(plugins):
            raise ValueError(f"{phase} does not cover every plugin exactly once")
        index = {plugin: position for position, plugin in enumerate(order)}
        for consumer, spec in normalized.items():
            for requirement in spec["requires"]:
                owners = providers.get(requirement, set()) - {consumer}
                if not owners or any(
                    (index[owner] < index[consumer]) != (phase != "retire")
                    for owner in owners
                ):
                    raise ValueError(f"{phase}: dependency {requirement} of {consumer} is out of order or absent")
    return {
        "plugins": normalized,
        "routes": sorted(routes),
        "scenarios": {
            name: {key: result[key] for key in ("error", "terminal")}
            for name, result in scenarios.items()
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    observations = []
    for path in (args.reference, args.candidate):
        try:
            observations.append(normalize(json.loads(path.read_text(encoding="utf-8-sig"))))
        except (OSError, KeyError, TypeError, ValueError) as error:
            parser.exit(2, f"{path}: {error}\n")
    reference, candidate = observations
    differences = {
        key: {"reference": reference[key], "candidate": candidate[key]}
        for key in reference if reference[key] != candidate[key]
    }
    print(json.dumps(differences, ensure_ascii=False, indent=2, sort_keys=True))
    return int(bool(differences))


if __name__ == "__main__":
    raise SystemExit(main())
