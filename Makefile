.PHONY: help build test lint netbox-up netbox-down netbox-logs seed render diff docs deploy status backup metrics push verify chaos destroy clean

NETBOX_COMPOSE := docker compose -f infra/netbox/docker-compose.yml

help:
	@echo "dc-fabric-forge — Rust-driven NetBox -> Containerlab Nokia SR Linux EVPN-VXLAN Fabric"
	@echo ""
	@echo "  make build        Build the fabric-forge Rust workspace"
	@echo "  make test         Run all Rust unit & mock integration tests"
	@echo "  make lint         Run cargo clippy across the workspace"
	@echo "  make netbox-up    Start self-contained NetBox 4.x stack"
	@echo "  make netbox-down  Stop NetBox 4.x stack"
	@echo "  make seed         Idempotently seed NetBox from intent/fabric.yaml"
	@echo "  make render       Compile NetBox SoT -> generated/ topology & SR Linux configs"
	@echo "  make diff         Diff NetBox SoT against rendered configs"
	@echo "  make docs         Generate Mermaid, Graphviz DOT & As-Built Markdown docs"
	@echo "  make deploy       Deploy Containerlab EVPN-VXLAN fabric"
	@echo "  make status       Display live switch operational dashboard"
	@echo "  make backup       Snapshot running JSON configs from all switches"
	@echo "  make metrics      Export live Prometheus metrics (.prom)"
	@echo "  make push         Push Day-2 config updates via SR Linux JSON-RPC"
	@echo "  make verify       Run control-plane, data-plane, LLDP & SoT drift verification"
	@echo "  make chaos        Run automated Spine Failover Chaos Drill"
	@echo "  make destroy      Tear down Containerlab topology"

build:
	cargo build --workspace

test:
	cargo test --workspace

lint:
	cargo clippy --workspace --all-targets -- -D warnings

netbox-up:
	$(NETBOX_COMPOSE) up -d

netbox-down:
	$(NETBOX_COMPOSE) down

netbox-logs:
	$(NETBOX_COMPOSE) logs -f netbox

seed:
	cargo run -p fabric-cli -- seed --intent intent/fabric.yaml

render:
	cargo run -p fabric-cli -- render --templates templates --out generated

diff:
	cargo run -p fabric-cli -- diff --templates templates --out generated

docs:
	cargo run -p fabric-cli -- docs --inventory generated/inventory.json --out generated/docs

deploy:
	cargo run -p fabric-cli -- deploy --topology generated/topology.clab.yml

status:
	cargo run -p fabric-cli -- status --inventory generated/inventory.json

backup:
	cargo run -p fabric-cli -- backup --inventory generated/inventory.json --out generated/backups

metrics:
	cargo run -p fabric-cli -- export-metrics --inventory generated/inventory.json --out generated/fabric.prom

push:
	cargo run -p fabric-cli -- push --out generated

verify:
	cargo run -p fabric-cli -- verify --inventory generated/inventory.json

chaos:
	cargo run -p fabric-cli -- chaos --inventory generated/inventory.json --spine spine-02

destroy:
	cargo run -p fabric-cli -- destroy --topology generated/topology.clab.yml

clean:
	rm -rf generated
