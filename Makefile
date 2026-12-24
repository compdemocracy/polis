## Examples:
# make start                      - runs against main development `.env` file
# make PROD start                 - runs against `prod.env` config file
# make TEST e2e                   - runs tests
# make ENV_FILE=custom.env start  - runs against parameters in `custom.env` config file
# make build-web-assets           - build and extract web assets

SHELL=/bin/bash
E2E_RUN = cd e2e;

define parse_env_value
$(shell grep -e ^$(1) ${ENV_FILE} | awk -F'[=]' '{gsub(/ /,"");print $$2}')
endef

define parse_env_bool
$(if $(filter false,$(1)),false,true)
endef

# Default environment and settings (dev)
export ENV_FILE = .env

# Serialize configuration selectors and destructive operations, even with make -j.
.NOTPARALLEL:
export CONFIRM_DATA_LOSS DUMP

# Lazy evaluation of expensive environment parsing - only when needed
define get_env_vars
	$(eval export TAG = $(call parse_env_value,TAG))
	$(eval export GIT_HASH = $(shell git rev-parse HEAD))
	$(eval POLIS_BUILD_IDENTITY := $(shell python3 scripts/build_identity.py --format env))
	$(eval export POLIS_BUILD_DISTANCE = $(patsubst distance=%,%,$(filter distance=%,$(POLIS_BUILD_IDENTITY))))
	$(eval export POLIS_BUILD_SOURCE = $(patsubst source=%,%,$(filter source=%,$(POLIS_BUILD_IDENTITY))))
	$(eval export POLIS_BUILD_TAG = $(if $(filter channel=stable,$(POLIS_BUILD_IDENTITY)),v$(patsubst version_base=%,%,$(filter version_base=%,$(POLIS_BUILD_IDENTITY))),))
	$(eval POSTGRES_DOCKER_RAW = $(shell echo $(call parse_env_value,POSTGRES_DOCKER) | tr '[:upper:]' '[:lower:]'))
	$(eval export POSTGRES_DOCKER = $(call parse_env_bool,$(POSTGRES_DOCKER_RAW)))
	$(eval LOCAL_SERVICES_DOCKER_RAW = $(shell echo $(call parse_env_value,LOCAL_SERVICES_DOCKER) | tr '[:upper:]' '[:lower:]'))
	$(eval export LOCAL_SERVICES_DOCKER = $(call parse_env_bool,$(LOCAL_SERVICES_DOCKER_RAW)))
	$(eval USE_PRODCLONE_RAW = $(shell echo $(call parse_env_value,USE_PRODCLONE) | tr '[:upper:]' '[:lower:]'))
	$(eval USE_PRODCLONE = $(call parse_env_bool,$(USE_PRODCLONE_RAW)))
	$(eval export DB_INIT_MODE = $(if $(filter true,$(USE_PRODCLONE)),pdb,db))
	$(eval export POSTGRES_VOLUME = $(or $(POSTGRES_VOLUME),$(call parse_env_value,POSTGRES_VOLUME),$(if $(filter true,$(USE_PRODCLONE)),prodclone_data,postgres_data)))
	# Only set COMPOSE_FILE_ARGS if not already set by environment-specific targets
	$(eval COMPOSE_FILE_ARGS ?= -f docker-compose.yml -f docker-compose.dev.yml -f docker-compose.self-hosted.yml)
	$(eval COMPOSE_FILE_ARGS += $(if $(filter true,$(POSTGRES_DOCKER)),--profile postgres,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter true,$(LOCAL_SERVICES_DOCKER)),--profile local-services,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter 1,$(lastword $(call parse_env_value,POLIS_JOBS_MATH_WORKER=))),--profile math-worker,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter 1,$(lastword $(call parse_env_value,POLIS_JOBS_ROUTING_WORKER=))),--profile scores-worker,))
endef

# Support for detached mode
DETACH ?= false
DETACH_ARG = $(if $(filter true,$(DETACH)),-d,)

# Default compose file args - will be set lazily when needed

# Set up environment-specific values
define setup_env
	$(eval ENV_FILE = $(1))
	$(eval TAG = $(call parse_env_value,TAG))
	$(eval POSTGRES_DOCKER_RAW = $(shell echo $(call parse_env_value,POSTGRES_DOCKER) | tr '[:upper:]' '[:lower:]'))
	$(eval POSTGRES_DOCKER = $(call parse_env_bool,$(POSTGRES_DOCKER_RAW)))
	$(eval LOCAL_SERVICES_DOCKER_RAW = $(shell echo $(call parse_env_value,LOCAL_SERVICES_DOCKER) | tr '[:upper:]' '[:lower:]'))
	$(eval LOCAL_SERVICES_DOCKER = $(call parse_env_bool,$(LOCAL_SERVICES_DOCKER_RAW)))
	$(eval USE_PRODCLONE_RAW = $(shell echo $(call parse_env_value,USE_PRODCLONE) | tr '[:upper:]' '[:lower:]'))
	$(eval USE_PRODCLONE = $(call parse_env_bool,$(USE_PRODCLONE_RAW)))
	$(eval DB_INIT_MODE = $(if $(filter true,$(USE_PRODCLONE)),pdb,db))
	$(eval POSTGRES_VOLUME = $(or $(POSTGRES_VOLUME),$(call parse_env_value,POSTGRES_VOLUME),$(if $(filter true,$(USE_PRODCLONE)),prodclone_data,postgres_data)))
	$(eval COMPOSE_FILE_ARGS = $(2))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter true,$(POSTGRES_DOCKER)),--profile postgres,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter true,$(LOCAL_SERVICES_DOCKER)),--profile local-services,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter 1,$(lastword $(call parse_env_value,POLIS_JOBS_MATH_WORKER=))),--profile math-worker,))
	$(eval COMPOSE_FILE_ARGS += $(if $(filter 1,$(lastword $(call parse_env_value,POLIS_JOBS_ROUTING_WORKER=))),--profile scores-worker,))
endef

# Function to open psql shell
define psql_shell
	@docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} exec postgres \
	psql -U $(call parse_env_value,POSTGRES_USER) \
	-d $(call parse_env_value,POSTGRES_DB)
endef

PROD:
	$(call setup_env,prod.env,-f docker-compose.yml)

TEST:
	$(call setup_env,test.env,-f docker-compose.test.yml)

echo_vars:
	$(call get_env_vars)
	@echo ENV_FILE=${ENV_FILE}
	@echo POSTGRES_DOCKER=${POSTGRES_DOCKER}
	@echo LOCAL_SERVICES_DOCKER=${LOCAL_SERVICES_DOCKER}
	@echo USE_PRODCLONE=${USE_PRODCLONE}
	@echo DB_INIT_MODE=${DB_INIT_MODE}
	@echo POSTGRES_VOLUME=${POSTGRES_VOLUME}
	@echo TAG=${TAG}

pull: echo_vars ## Pull most recent Docker container builds (nightlies)
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} pull

start: echo_vars ## Start all Docker containers
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG}

stop: echo_vars ## Stop all Docker containers
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} down

rm-containers: echo_vars ## Remove Docker containers where (polis_tag="${TAG}")
	@echo 'removing filtered containers (polis_tag="${TAG}")'
	@-docker rm -f $(shell docker ps -aq --filter "label=polis_tag=${TAG}")

# The helper resolves the same Compose project/volume as the stack. It performs
# inspection and backup before stopping/removing anything in these targets.
SELFHOST_DB = bash scripts/selfhost-db.sh
SELFHOST_COMPOSE = ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE}

rm-volumes: echo_vars ## Remove this project's volumes after a database safety check; keep backups
	@$(SELFHOST_DB) remove $(SELFHOST_COMPOSE)

rm-images: echo_vars ## Remove Docker images where (polis_tag="${TAG}")
	@echo 'removing filtered images (polis_tag="${TAG}")'
	@-docker rmi -f $(shell docker images -q --filter "label=polis_tag=${TAG}")

rm-ALL: echo_vars ## Remove this project's containers and data volumes after a database safety check
	@$(SELFHOST_DB) remove-all $(SELFHOST_COMPOSE)

hash: ## Show current short hash
	@echo Git hash: ${GIT_HASH}

build: echo_vars ## [Re]Build all Docker containers
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} build

build-no-cache: echo_vars ## Build all Docker containers without cache
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} build --no-cache

start-recreate: echo_vars ## Start all Docker containers with recreated environments
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG} --force-recreate

start-rebuild: echo_vars ## Start all Docker containers, [re]building as needed
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG} --build

start-FULL-REBUILD: rm-ALL ## Back up and remove this project, then rebuild and start
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} build --no-cache
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG}

rebuild-web: echo_vars ## Rebuild and restart just the file-server container and its static assets, and client-participation-alpha
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG} --build --force-recreate file-server client-participation-alpha

rebuild-server: echo_vars ## Rebuild and restart just the server container
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG} --build --force-recreate server

rebuild-delphi: echo_vars ## Rebuild and restart just the delphi container
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG} --build --force-recreate delphi

build-web-assets: ## Build and extract static web assets for cloud deployment to `build` dir
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} create --build --force-recreate file-server
	$(MAKE) extract-web-assets

extract-web-assets: ## Extract static web assets from file-server to `build` dir
	/bin/rm -rf build
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} cp file-server:/app/build/ build

generate-jwt-keys: ## Generate JWT keys for participant authentication
	@echo "Generating JWT keys for participant authentication..."
	@if [ -f server/keys/jwt-private.pem ]; then \
		echo "JWT keys already exist. Use 'make regenerate-jwt-keys' to overwrite."; \
	else \
		node server/scripts/generate-jwt-keys.js; \
	fi

regenerate-jwt-keys: ## Regenerate JWT keys (overwrites existing)
	@echo "Regenerating JWT keys for participant authentication..."
	@rm -f server/keys/jwt-private.pem server/keys/jwt-public.pem
	@node server/scripts/generate-jwt-keys.js

# Database refresh helpers
refresh-db: echo_vars ## Back up and replace the selected database volume, then restart
	@$(SELFHOST_DB) refresh $(SELFHOST_COMPOSE)
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} build --no-cache postgres
	docker compose ${COMPOSE_FILE_ARGS} --env-file ${ENV_FILE} up ${DETACH_ARG}

db-dump: echo_vars ## Write a verified cluster dump to ./backups outside Docker
	@$(SELFHOST_DB) dump $(SELFHOST_COMPOSE)

db-restore: echo_vars ## Restore DUMP=file.sql.gz into an empty database volume
	@$(SELFHOST_DB) restore $(SELFHOST_COMPOSE)

db-backups: echo_vars ## List the nightly dumps retained in the backups volume
	@$(SELFHOST_DB) list $(SELFHOST_COMPOSE)

refresh-prodclone: ## Force prodclone mode, drop prodclone volume, and restart from prodclone.dump
	$(MAKE) USE_PRODCLONE=true refresh-db

refresh-devdb: ## Force dev DB mode (migrations), drop postgres_data volume, and restart
	$(MAKE) USE_PRODCLONE=false refresh-db

# ---------------------------------------------------------------------------- #
# P-022 §C — poller recovery matrix (R01-R12) on a REAL Postgres
# ---------------------------------------------------------------------------- #
# Reuses docker-compose.test.yml's postgres service (built from
# server/Dockerfile-db, which runs polis-migrate during fresh initialization) with docker-compose.recovery.yml overriding the
# host port and making the data directory a tmpfs, so every `up` re-runs initdb
# with the real migrations and nothing survives teardown.
#
# The suite FAILS rather than skips without a Postgres (P-022 §C Acceptance:
# "Missing Postgres is a failing required job, not pytest skip"), so this is the
# supported way to run it.
RECOVERY_PG_PORT ?= 25432
RECOVERY_COMPOSE = POLIS_RECOVERY_PG_PORT=$(RECOVERY_PG_PORT) docker compose \
	-f docker-compose.test.yml -f docker-compose.recovery.yml --env-file test.env
RECOVERY_PG_PASSWORD = $(shell grep -e ^POSTGRES_PASSWORD test.env | cut -d= -f2)
RECOVERY_PG_URL = postgresql://postgres:$(RECOVERY_PG_PASSWORD)@127.0.0.1:$(RECOVERY_PG_PORT)/polis-test
# Runs in a SUBSHELL so the `cd` cannot leak into the cleanup trap (which must
# still find this Makefile in the repository root).
RECOVERY_PYTEST = cd $(CURDIR)/delphi && POLIS_TEST_POSTGRES_URL="$(RECOVERY_PG_URL)" uv run --no-sync pytest

test-recovery-up: ## Start the recovery suite's Postgres (real migrations, ephemeral)
	python3 ci/host_ports.py database-ports "$(RECOVERY_PG_PORT)"
	$(RECOVERY_COMPOSE) up -d --force-recreate postgres
	@echo "waiting for postgres to become healthy on port $(RECOVERY_PG_PORT)..."
	@cid=$$($(RECOVERY_COMPOSE) ps -q postgres); \
	for i in $$(seq 1 60); do \
		s=$$(docker inspect -f '{{.State.Health.Status}}' $$cid 2>/dev/null); \
		if [ "$$s" = "healthy" ]; then echo "postgres healthy"; exit 0; fi; \
		sleep 1; \
	done; \
	echo "postgres did not become healthy"; exit 1

test-recovery-down: ## Stop and remove the recovery suite's Postgres
	$(RECOVERY_COMPOSE) down -v --remove-orphans

test-recovery: ## Run the P-022 recovery matrix (R01-R12) on a real Postgres
	@$(MAKE) test-recovery-up
	@set -e; trap '$(MAKE) test-recovery-down' EXIT; \
		( $(RECOVERY_PYTEST) tests/poller -q -rxX )

test-recovery-races: ## Re-run the deterministic race schedules 20x (P-022 acceptance)
	@$(MAKE) test-recovery-up
	@set -e; trap '$(MAKE) test-recovery-down' EXIT; \
		for i in $$(seq 1 20); do \
			echo "=== race iteration $$i/20 ==="; \
			( $(RECOVERY_PYTEST) \
				tests/poller/recovery/test_r02_newer_revote_during_retry.py \
				tests/poller/recovery/test_r04_park_unpark_races.py \
				tests/poller/recovery/test_r06_lru_in_flight.py \
				tests/poller/recovery/test_r09_partial_tables_readers.py \
				tests/poller/recovery/test_atomic_publish.py::test_blocked_zid_does_not_block_other_zid_transactions \
				tests/poller/recovery/test_r12_publication_cursor.py \
				tests/poller/test_park_rebuild_recovery.py \
				-q ) || exit 1; \
		done; \
		echo "20/20 race iterations passed"

vote-convention-gate: ## P-078: load the vote fixtures at both storage signs and compare every vote suite (PYTHON=, VOTE_GATE_STRICT=1)
	ci/vote_convention/run.sh

vote-sign-lint: ## P-078: fail on a new vote-sign literal outside the chokepoint modules
	python3 ci/vote_convention/sign_lint.py

e2e-install: e2e/node_modules ## Install Cypress E2E testing tools
	$(E2E_RUN) npm ci --ignore-scripts
	$(E2E_RUN) npm run install:browser

e2e-run: ## Run E2E tests except those which require 3rd party services
	$(E2E_RUN) npm run test

e2e-run-all: ## Run E2E tests: all
	$(E2E_RUN) npm run test:all

e2e-run-interactive: ## Run E2E tests: interactively
	$(E2E_RUN) npx cypress open

psql-shell: echo_vars ## Open psql shell for the default environment
		@if [ "${POSTGRES_DOCKER}" != "true" ]; then \
				echo "PostgreSQL is not running in Docker. Exiting."; \
				exit 1; \
		fi
		$(call psql_shell)

start-prodclone: ## Start with production clone database (USE_PRODCLONE=true)
	$(MAKE) USE_PRODCLONE=true start

# Helpful CLI shortcuts
rbs: start-rebuild

%:
	@true

.PHONY: help start stop db-dump db-restore db-backups \
	build-no-cache build-web-assets \
	e2e-install e2e-run e2e-run-all e2e-run-interactive \
	extract-web-assets generate-jwt-keys hash psql-shell pull \
	rebuild-delphi rebuild-server rebuild-web \
	refresh-db refresh-devdb refresh-prodclone regenerate-jwt-keys \
	rm-ALL rm-containers rm-images rm-volumes \
	start-FULL-REBUILD start-prodclone start-rebuild start-recreate \
	test-recovery test-recovery-up test-recovery-down test-recovery-races \
	vote-convention-gate vote-sign-lint


help: ## Show this help message
	@echo 'Usage: make <command>'
	@echo
	@echo 'where <command> can be one or more of the following:'
	@echo
	@grep -E '^[a-zA-Z0-9_-]+:.*##' $(MAKEFILE_LIST) | \
		sed 's/:.*##/|/' | \
		awk -F'|' '{printf "\033[36m%-24s\033[0m %s\n", $$1, $$2}'
	@echo
	@echo 'By default, runs against the configuration specified in `.env` file (see `example.env` for a template).'
	@echo
	@echo 'As specified above, the config file can be overridden using `PROD` or `TEST` commands, and a custom config file'
	@echo 'can also be specified by explicitly setting the `ENV_FILE` variable, like: `make ENV_FILE=custom.env <command>`.'
	@echo
	@echo 'To run docker compose in detached mode, set DETACH=true, like: `make DETACH=true start`.'
	@echo
	@echo 'Note that different values of `TAG` specified in your config file will result in different container and asset'
	@echo 'builds, which can be useful for (e.g.) testing out features while preserving mainline branch builds.'

.DEFAULT_GOAL := help

# Hosted verification commands with local entry points.

.PHONY: check-client-alpha
check-client-alpha: ## Run the client-alpha verification commands
	@bash ci/local/client-alpha.sh

.PHONY: check-client-admin
check-client-admin: ## Run the client-admin verification commands
	@bash ci/local/client-admin.sh

.PHONY: check-client-report
check-client-report: ## Run the client-report verification commands
	@bash ci/local/client-report.sh

.PHONY: check-client-topic-map
check-client-topic-map: ## Run the topic map package's tests
	@bash ci/local/client-topic-map.sh

.PHONY: check-client-topic-map-embed
check-client-topic-map-embed: ## Run the topic map page's tests and build
	@bash ci/local/client-topic-map-embed.sh

.PHONY: check-client-topic-report
check-client-topic-report: ## Run the topic report page's tests and build
	@bash ci/local/client-topic-report.sh

.PHONY: check-lint
check-lint: ## Run the lint verification commands
	@bash ci/local/lint.sh

.PHONY: check-job-provenance
check-job-provenance: ## Run the job-provenance verification commands
	@bash ci/local/job-provenance.sh

.PHONY: check-vote-sign-lint
check-vote-sign-lint: ## Run the vote-sign-lint verification commands
	@bash ci/local/vote-sign-lint.sh

.PHONY: check-coordinator
check-coordinator: ## Run the coordinator verification commands
	@bash ci/local/coordinator.sh

.PHONY: check-job-views
check-job-views: ## Run job-views checks
	@bash ci/local/job-views.sh

.PHONY: check-route-census
check-route-census: ## Compare the committed route census with source and runtime
	bash ci/local/route-census.sh

.PHONY: check-routing-recordings
check-routing-recordings: ## Run routing-recordings checks
	@bash ci/local/routing-recordings.sh

.PHONY: check-queue-rs
check-queue-rs: ## Run queue-rs checks
	@bash ci/local/queue-rs.sh

.PHONY: check-polis-migrate
check-polis-migrate: ## Run polis-migrate checks
	@bash ci/local/polis-migrate.sh

.PHONY: check-polis-topic-map
check-polis-topic-map: ## Run the topic map generator's checks
	@bash ci/local/polis-topic-map.sh

.PHONY: check-polis-topic-names
check-polis-topic-names: ## Run the topic namer's checks (offline, no model call)
	@bash ci/local/polis-topic-names.sh

.PHONY: check-polis-routing-equation
check-polis-routing-equation: ## Run the routing equation crate's checks
	@bash ci/local/polis-routing-equation.sh

.PHONY: check-polis-pca-kmeans
check-polis-pca-kmeans: ## Run the vote matrix, PCA and k-means crate's checks
	@bash ci/local/polis-pca-kmeans.sh

.PHONY: check-polis-math-outputs
check-polis-math-outputs: ## Run the math outputs crate's checks (tallies, priorities, companions, document, moderation, capture; its dependents rule)
	@bash ci/local/polis-math-outputs.sh

.PHONY: check-polis-math-parity
check-polis-math-parity: ## Run the math parity crate's checks (case, recording, rules, comparer; its dependents rule)
	@bash ci/local/polis-math-parity.sh

.PHONY: check-polis-math-observer
check-polis-math-observer: ## Run the whole-document observer's checks (unit, database and public replay tests; needs POLIS_JOBS_TEST_DATABASE_URL; its dependents rule)
	@bash ci/local/polis-math-observer.sh

.PHONY: check-production-compile-set
check-production-compile-set: ## Build the Delphi and API images' Rust binaries from a copy of only what those images copy (queue-rs and the VERSION files; not the migration image)
	@bash ci/local/production-compile-set.sh

.PHONY: check-polis-routing-draw
check-polis-routing-draw: ## Run the routing draw crate's checks (the draw over given weights)
	@bash ci/local/polis-routing-draw.sh

.PHONY: check-polis-learning-draw
check-polis-learning-draw: ## Run the learning draw crate's checks
	@bash ci/local/polis-learning-draw.sh

.PHONY: check-topic-probe-reader
check-topic-probe-reader: ## Run the topic comparison probe reader's checks (needs POLIS_JOBS_TEST_DATABASE_URL)
	@bash ci/local/topic-probe-reader.sh

.PHONY: check-topic-comparison
check-topic-comparison: ## Run the topic comparison probe's checks, reader and runner and both together (needs POLIS_JOBS_TEST_DATABASE_URL and POLIS_TOPIC_PROBE_RUNTIME)
	@bash ci/local/topic-comparison.sh

.PHONY: check-polis-routing-plan
check-polis-routing-plan: ## Run the routing plan crate's checks (the frames adapter)
	@bash ci/local/polis-routing-plan.sh

.PHONY: check-job-graphs
check-job-graphs: ## Run job-graphs checks
	@bash ci/local/job-graphs.sh

.PHONY: check-vote-conventions
check-vote-conventions: ## Run vote-conventions checks
	@bash ci/local/vote-conventions.sh

.PHONY: check-mixed-identity
check-mixed-identity: ## Run mixed-identity checks
	@bash ci/local/mixed-identity.sh

.PHONY: check-dynamo-removal
check-dynamo-removal: ## Run dynamo-removal checks
	@bash ci/local/dynamo-removal.sh

.PHONY: check-embeddings-table
check-embeddings-table: ## Run embeddings-table checks
	@bash ci/local/embeddings-table.sh

.PHONY: check-tls-trust
check-tls-trust: ## Run tls-trust checks
	@bash ci/local/tls-trust.sh

.PHONY: check-identity-recordings
check-identity-recordings: ## Run identity-recordings checks
	@bash ci/local/identity-recordings.sh

.PHONY: check-treevite-recordings
check-treevite-recordings: ## Run treevite-recordings checks
	@bash ci/local/treevite-recordings.sh

.PHONY: check-post-comments-recordings
check-post-comments-recordings: ## Run post-comments-recordings checks
	@bash ci/local/post-comments-recordings.sh

.PHONY: check-polis-cli-differential
check-polis-cli-differential: ## Run polis-cli-differential checks
	@bash ci/local/polis-cli-differential.sh

.PHONY: check-polis-api
check-polis-api: ## Run polis-api checks
	@bash ci/local/polis-api.sh

.PHONY: check-polis-api-native
check-polis-api-native:
	@bash ci/local/polis-api.sh --part native

.PHONY: check-polis-api-native-ordinary
check-polis-api-native-ordinary:
	@bash ci/local/polis-api.sh --part native-ordinary

.PHONY: check-polis-api-native-older
check-polis-api-native-older:
	@bash ci/local/polis-api.sh --part native-older

.PHONY: check-polis-api-native-release
check-polis-api-native-release:
	@bash ci/local/polis-api.sh --part native-release

.PHONY: check-polis-api-images
check-polis-api-images:
	@bash ci/local/polis-api.sh --part images

.PHONY: check-polis-api-routing
check-polis-api-routing:
	@bash ci/local/polis-api.sh --part routing

.PHONY: check-polis-api-shadow
check-polis-api-shadow:
	@bash ci/local/polis-api.sh --part shadow

.PHONY: check-collective-statement-recordings
check-collective-statement-recordings: ## Run collective-statement-recordings checks
	@bash ci/local/collective-statement-recordings.sh

.PHONY: check-delphi-characterization
check-delphi-characterization: ## Run delphi-characterization checks
	@bash ci/local/delphi-characterization.sh

.PHONY: check-server-integration
check-server-integration: ## Run server-integration checks
	@bash ci/local/server-integration.sh

.PHONY: check-delphi-python-tests
check-delphi-python-tests: ## Run delphi-python-tests checks
	@bash ci/local/delphi-python-tests.sh

.PHONY: check-polis-cli
check-polis-cli: ## Run polis-cli checks
	@bash ci/local/polis-cli.sh

.PHONY: check-dynamo-writers
check-dynamo-writers: ## Run dynamo-writers checks
	@bash ci/local/dynamo-writers.sh

.PHONY: check-delphi-result-reads
check-delphi-result-reads: ## Run delphi-result-reads checks
	@bash ci/local/delphi-result-reads.sh

.PHONY: check-production-import
check-production-import: ## Run production-import checks
	@bash ci/local/production-import.sh

.PHONY: check-delphi-shadow-cpu-priority
check-delphi-shadow-cpu-priority: ## Run the Delphi shadow's CPU priority load test (a quiet host)
	@bash ci/local/delphi-shadow-cpu-priority.sh

.PHONY: check-shadow-graph-recovery
check-shadow-graph-recovery: ## Run the Delphi shadow's job graph recovery proofs in Docker
	@bash ci/local/shadow-graph-recovery.sh

.PHONY: check-client-errors
check-client-errors: ## Run client error reporting behaviour and path checks
	@bash ci/local/client-errors.sh

.PHONY: check-nginx-upstreams
check-nginx-upstreams: ## Check that production starts every nginx upstream
	@python3 file-server/nginx/test-production-upstreams.py

.PHONY: check-host-ports
check-host-ports:
	bash ci/local/host-ports.sh
