"""Compare complete host observations using the A03 comparison protocol."""

import argparse
import json
import re
from pathlib import Path


PHASES = ("mount", "ready", "retire")
SCENARIOS = {"normal", "startup_failure", "missing_dependency"}


def lifecycle_order(events):
    order = {phase: [] for phase in PHASES}
    reached = {phase: set() for phase in PHASES}
    for event in events:
        phase, plugin = event["phase"], event["plugin"]
        if phase not in order or not isinstance(plugin, str) or not plugin:
            raise ValueError(f"invalid lifecycle event: {event!r}")
        index = PHASES.index(phase)
        if plugin in reached[phase]:
            raise ValueError(f"{phase}: repeated lifecycle event for {plugin}")
        if index and plugin not in reached[PHASES[index - 1]]:
            raise ValueError(f"{phase}: previous lifecycle event for {plugin} is missing")
        reached[phase].add(plugin)
        order[phase].append(plugin)
    return order


def normalize(observation, *, release=False, include_order=False):
    registry = observation.get("inventory")
    plugins = registry["plugins"] if registry is not None else observation["plugins"]
    if not plugins:
        raise ValueError("plugin inventory is empty")
    normalized = plugins if registry is not None else {
        plugin: {key: sorted(set(spec[key])) for key in ("requires", "provides")}
        for plugin, spec in plugins.items()
    }
    edges = []
    if registry is not None:
        for plugin, spec in plugins.items():
            for dependency in spec["dependencies"]:
                for provider in dependency["providers"]:
                    if provider not in plugins:
                        raise ValueError(f"unknown provider {provider} for {plugin}")
                    if dependency["required"] and provider != plugin:
                        edges.append((provider, plugin, dependency["service"]))
        routes = [(row["method"], row["path"]) for row in registry["routes"]]
    else:
        providers = {}
        for plugin, spec in normalized.items():
            for service in spec["provides"]:
                providers.setdefault(service, set()).add(plugin)
        for consumer, spec in normalized.items():
            for requirement in spec["requires"]:
                owners = providers.get(requirement, set()) - {consumer}
                if not owners:
                    raise ValueError(f"dependency {requirement} of {consumer} is absent")
                edges.extend((owner, consumer, requirement) for owner in owners)
        routes = [tuple(route) for route in observation["routes"]]
    if not routes or len(routes) != len(set(routes)) or any(
        len(route) != 2 or route[0] != route[0].upper() or not route[1].startswith("/")
        for route in routes
    ):
        raise ValueError("invalid or duplicate routes")
    scenarios = observation["scenarios"]
    required_scenarios = SCENARIOS | ({"shutdown_failure"} if release else set())
    if set(scenarios) != required_scenarios:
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
    orders = lifecycle_order(normal["events"]) if release else normal
    for phase in PHASES:
        order = orders[phase]
        if len(order) != len(plugins) or set(order) != set(plugins):
            raise ValueError(f"{phase} does not cover every plugin exactly once")
        index = {plugin: position for position, plugin in enumerate(order)}
        for provider, consumer, requirement in edges:
            if (index[provider] < index[consumer]) != (phase != "retire"):
                raise ValueError(f"{phase}: dependency {requirement} of {consumer} is out of order")
    result = {
        "plugins": normalized,
        "routes": sorted(routes),
        "scenarios": {
            name: {key: result[key] for key in ("error", "terminal")}
            for name, result in scenarios.items()
        },
    }

    if registry is not None:
        result["route_registrations"] = sorted(registry["routes"], key=lambda row: (row["method"], row["path"]))
    if release:
        for scenario, expected in (("startup_failure", "Open(AddrInUse)"),
                                   ("missing_dependency", "Plan(MissingProvider)")):
            if scenarios[scenario]["error"] != expected:
                raise ValueError(f"{scenario}: expected typed failure {expected}")
        direct_routes = registry.get("direct_routes") if registry is not None else None
        if not isinstance(direct_routes, list) or not direct_routes or any(
            not isinstance(row, list) or len(row) != 2
            or not isinstance(row[0], str) or not row[0].isascii()
            or not row[0].isalpha() or row[0] != row[0].upper()
            or not isinstance(row[1], str) or not row[1].startswith("/")
            for row in direct_routes
        ):
            raise ValueError("release comparison requires a valid runtime direct route inventory")
        if len({tuple(row) for row in direct_routes}) != len(direct_routes):
            raise ValueError("duplicate runtime direct routes")
        result["direct_routes"] = sorted(direct_routes)
        static_routes = observation["static_routes"]
        if not static_routes or not any(static_routes.values()):
            raise ValueError("missing observed static routes")
        for path, methods in static_routes.items():
            if not path.startswith("/") or not isinstance(methods, list) or any(
                not isinstance(method, str) or not method.isascii() or not method.isalpha()
                or method != method.upper() for method in methods
            ):
                raise ValueError(f"invalid static route observation: {path!r}")
        result["static_routes"] = {path: sorted(set(methods)) for path, methods in static_routes.items()}
        for name, scenario in scenarios.items():
            if type(scenario["exit_code"]) is not int:
                raise ValueError(f"{name}: missing process exit code")
            if (scenario["exit_code"] == 0) != (name == "normal"):
                raise ValueError(f"{name}: unexpected process exit code")
            result["scenarios"][name]["exit_code"] = scenario["exit_code"]
    if include_order:
        result["order"] = {phase: orders[phase] for phase in PHASES}
        if release:
            result["provenance"] = observation["provenance"]
    return result


def validate_release_pair(reference, candidate):
    first, second = (record["provenance"] for record in (reference, candidate))
    if (first["host"], second["host"]) != ("default", "custom"):
        raise ValueError("expected default reference and custom candidate")
    for key, length in (("core_revision", 40), ("artifact_sha256", 64), ("execution_id", 32)):
        for record in (first, second):
            if not re.fullmatch(rf"[0-9a-f]{{{length}}}", record[key]):
                raise ValueError(f"invalid release provenance field {key}")
    if first["core_revision"] != second["core_revision"]:
        raise ValueError("release observations use different Core commits")
    for key in ("artifact_sha256", "execution_id"):
        if first[key] == second[key]:
            raise ValueError(f"expected separate release observations with distinct {key}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path, nargs="?")
    parser.add_argument("candidate", type=Path, nargs="?")
    parser.add_argument("--release", action="store_true", help="require live static routes and failure exit codes")
    parser.add_argument("--normalized-dir", type=Path, help="save both normalized observations")
    parser.add_argument("--capture", type=Path, help="read inventories and live evidence from capture_bootstrap_release.py")
    args = parser.parse_args()
    if args.capture and not args.release:
        parser.error("--capture requires --release")
    if args.capture and (args.reference or args.candidate):
        parser.error("--capture already supplies both observations")
    try:
        if args.capture:
            capture = json.loads(args.capture.read_text(encoding="utf-8-sig"))
            raw = []
            for name in ("reference", "candidate"):
                host = capture[name]
                normal = host["scenarios"]["normal"]
                raw.append({"provenance": host["provenance"], "scenarios": host["scenarios"],
                            "static_routes": normal["static_routes"], "inventory": normal["inventory"]})
        else:
            if not args.reference or not args.candidate:
                parser.error("supply both observation files or --capture")
            raw = [json.loads(path.read_text(encoding="utf-8-sig"))
                   for path in (args.reference, args.candidate)]
        if args.release:
            validate_release_pair(*raw)
            if any(item.get("inventory") is None for item in raw):
                raise ValueError("release comparison requires runtime inventory from each host")
        observations = [normalize(item, release=args.release, include_order=bool(args.normalized_dir))
                        for item in raw]
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(2, f"{error}\n")
    reference, candidate = observations
    if args.normalized_dir:
        try:
            args.normalized_dir.mkdir(parents=True, exist_ok=True)
            for name, observation in zip(("reference", "candidate"), observations):
                path = args.normalized_dir / f"{name}.normalized.json"
                with path.open("x", encoding="utf-8") as output:
                    output.write(json.dumps(observation, ensure_ascii=False, indent=2, sort_keys=True) + "\n")
        except OSError as error:
            parser.exit(2, f"{error}\n")
    differences = {
        key: {"reference": reference.get(key), "candidate": candidate.get(key)}
        for key in reference.keys() | candidate.keys()
        if key not in {"order", "provenance"} and reference.get(key) != candidate.get(key)
    }
    print(json.dumps(differences, ensure_ascii=False, indent=2, sort_keys=True))
    return int(bool(differences))


if __name__ == "__main__":
    raise SystemExit(main())
