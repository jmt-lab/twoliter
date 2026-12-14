TOP := $(dir $(abspath $(firstword $(MAKEFILE_LIST))))

BOTTLEROCKET_SDK_VERSION ?= v0.66.0
BOTTLEROCKET_SDK_IMAGE ?= public.ecr.aws/bottlerocket/bottlerocket-sdk:$(BOTTLEROCKET_SDK_VERSION)

.PHONY: design
design: ## render design diagrams
	./docs/design/bin/render-plantuml.sh \
		./docs/design/diagrams/build-sequence.plantuml \
		./docs/design/diagrams/build-sequence.svg

.PHONY: attributions
attributions:
	docker build \
		--build-arg BOTTLEROCKET_SDK_IMAGE=$(BOTTLEROCKET_SDK_IMAGE) \
		--build-arg UID=$(shell id -u) \
		--build-arg GID=$(shell id -g) \
		--tag twoliter-attributions-image:latest \
		-f "$(TOP)/tools/attribution/Dockerfile.attribution" \
		.
	docker run --rm \
		--volume "$(TOP):/src" \
		--user "$(shell id -u):$(shell id -g)" \
		--security-opt label=disable \
		--workdir "/src" \
		twoliter-attributions-image:latest \
		bash -c "/src/tools/attribution/attribution.sh"

	docker rmi twoliter-attributions-image:latest

.PHONY: deny
deny:
	cargo deny --no-default-features check licenses bans sources

.PHONY: clippy
clippy:
	cargo clippy --locked -- -D warnings --no-deps

.PHONY: fmt
fmt:
	cargo fmt --check

.PHONY: test
test:
	cargo test --release --locked

.PHONY: integ
integ:
	cargo test --manifest-path tests/integration-tests/Cargo.toml -- --include-ignored

# pint must not use artifact dependencies or link the crates they replace (docs/pint/02).
PINT_RETIRED_CRATES := twoliter-tool-|include-env-compressed|krane-bundle|unplug|pipesys|oci-cli-wrapper

# The artifact check reads the declared dependencies from `cargo metadata`, so dependencies
# that inherit `artifact` through `workspace = true` count, for every crate in pint's tree
# (`cargo metadata` unifies features across the workspace; `cargo tree -p pint` does not).
PINT_BINDEPS_JQ := ($$crates | split("\n") | map(select(. != ""))) as $$names \
	| .packages[] | select(.name | IN($$names[])) | . as $$pkg \
	| .dependencies[] | select(.artifact != null and .kind != "dev" and (.name | IN($$names[]))) \
	| "\($$pkg.name) -> \(.name) (artifact \(.artifact.kinds | join(", ")))"

.PHONY: pint-guard
pint-guard:
	@mkdir -p "$(TOP)/target"
	@cargo tree --locked -p pint -e normal,build --prefix none > "$(TOP)/target/pint-tree.txt"
	@if grep -En '^($(PINT_RETIRED_CRATES))' "$(TOP)/target/pint-tree.txt"; then \
		echo "pint depends on a retired crate" >&2; exit 1; \
	fi
	@cut -d' ' -f1 "$(TOP)/target/pint-tree.txt" | sort -u > "$(TOP)/target/pint-crates.txt"
	@cargo metadata --locked --format-version 1 \
		| jq -r --rawfile crates "$(TOP)/target/pint-crates.txt" '$(PINT_BINDEPS_JQ)' \
		> "$(TOP)/target/pint-bindeps.txt"
	@if [ -s "$(TOP)/target/pint-bindeps.txt" ]; then \
		cat "$(TOP)/target/pint-bindeps.txt" >&2; \
		echo "pint must not use artifact dependencies" >&2; exit 1; \
	fi
	@echo "pint-guard: ok"

# Builds an external checkout with twoliter and with `pint build --legacy-layout`, in copies, and
# compares the outputs (docs/pint/11 §3). TARGET is one or more `package:<name>`, `kit:<name>`, or
# `variant:<name>`; the default is every kit.
#   make pint-diff REPO=../bottlerocket-core-kit [TARGET=kit:bottlerocket-core-kit] [ARCH=x86_64]
.PHONY: pint-diff
pint-diff:
	@if [ -z "$(REPO)" ]; then \
		echo "usage: make pint-diff REPO=<checkout> [TARGET=<kind>:<name> ...] [ARCH=<arch>]" >&2; \
		exit 2; \
	fi
	cargo build --release --locked -p twoliter -p pint -p pint-diff
	"$(TOP)/target/release/pint-diff" $(if $(ARCH),--arch $(ARCH)) run \
		--repo "$(abspath $(REPO))" \
		--twoliter "$(TOP)/target/release/twoliter" \
		--pint "$(TOP)/target/release/pint" \
		$(foreach t,$(TARGET),--target $(t))

.PHONY: check
check: fmt clippy deny pint-guard attributions test integ

.PHONY: build
build: check
	cargo build --release --locked
