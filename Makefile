# Root convenience targets for ldlt-gkern.
# Commands mirror config/default.json; pin files: .python-version, rust-toolchain.toml, .nvmrc.

.PHONY: help test test-phase1 test-phase2 test-phase3 test-oracle config-check docker-build

help:
	@echo "Targets:"
	@echo "  test           Run root test suite (uv run pytest -v)"
	@echo "  test-phase1    Run Phase 1 adapter conformance (python3 phase1/conformance/run_conformance.py)"
	@echo "  test-phase2    Run Phase 2 CI gates (bash phase2/ci/check_phase2.sh)"
	@echo "  test-phase3    Run Phase 3 CI gates (bash phase3/ci/check_phase3.sh)"
	@echo "  test-oracle    Run Python oracle golden conformance 19/19 (grounded-kernel/.venv/bin/python experiments/conformance/runner.py)"
	@echo "  config-check   Validate config/default.json, schema and toolchain pin files"
	@echo "  docker-build   Build local Docker image (requires Dockerfile from CI/Docker setup)"

test:
	uv run pytest -v

test-phase1:
	python3 phase1/conformance/run_conformance.py

test-phase2:
	bash phase2/ci/check_phase2.sh

test-phase3:
	bash phase3/ci/check_phase3.sh

test-oracle:
	grounded-kernel/.venv/bin/python experiments/conformance/runner.py

config-check:
	@python3 -c 'import json, pathlib; root = pathlib.Path("."); cfg = json.loads((root / "config/default.json").read_text(encoding="utf-8")); schema = json.loads((root / "config/default.schema.json").read_text(encoding="utf-8")); req = ["schema_version", "project", "workspace", "runtimes", "commands", "phases", "conformance", "llm_eval", "security", "artifacts"]; missing = [k for k in req if k not in cfg]; assert not missing, "missing keys: %r" % missing; assert isinstance(schema, dict) and schema.get("$$schema", "").endswith("2020-12/schema"), "schema not draft 2020-12"; assert cfg["llm_eval"]["status"] == "DEFERRED_NO_ENDPOINT"; assert cfg["llm_eval"]["model_calls"] is False; assert cfg["llm_eval"]["baseline"] is None; assert cfg["security"]["network"]["allow_network"] is False; assert cfg["security"]["network"]["model_calls"] is False; assert cfg["security"]["secrets"]["in_config"] is False; bad = []; walk = lambda v: None if not isinstance(v, (dict, list, str)) else ([(walk(x) for x in v.values())] if isinstance(v, dict) else ([(walk(x) for x in v)] if isinstance(v, list) else ([bad.append(v)] if (v.startswith("/") or v.startswith("~") or "/Users/" in v) else []))); walk(cfg); assert not bad, "absolute/home paths found: %r" % bad; assert (root / ".python-version").read_text(encoding="utf-8").strip() == cfg["runtimes"]["python"]["version"]; assert (root / ".nvmrc").read_text(encoding="utf-8").strip() == cfg["runtimes"]["node"]["version"]; rs = (root / "rust-toolchain.toml").read_text(encoding="utf-8"); assert ("channel = \"%s\"" % cfg["runtimes"]["rust"]["version"]) in rs; assert "rustfmt" in rs and "clippy" in rs; print("config check OK: config/default.json + config/default.schema.json parse; %d keys; pins python=%s rust=%s node=%s; llm_eval=%s model_calls=%s" % (len(req), cfg["runtimes"]["python"]["version"], cfg["runtimes"]["rust"]["version"], cfg["runtimes"]["node"]["version"], cfg["llm_eval"]["status"], str(cfg["llm_eval"]["model_calls"]).lower()))'

docker-build:
	docker build -t ldlt-gkern:local .
