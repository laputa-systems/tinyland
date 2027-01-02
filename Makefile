TEST_IMAGE := tinyland-tests:local

.PHONY: test test-ci lint test-image bench bench-check bench-list

test: test-image
	sh scripts/bench-selftest.sh
	mkdir -p .work/kache-cache
	docker run --rm --init --cpus 4 --memory 8g --memory-swap 8g \
		-v "$(CURDIR)/.work/kache-cache:/root/.cache/kache" $(TEST_IMAGE)
	docker run --rm --network none --init --cpus 4 --memory 8g --memory-swap 8g \
		-v "$(CURDIR)/.work/kache-cache:/root/.cache/kache" $(TEST_IMAGE) sh tinyland/harness/remote-only.sh

test-ci: test

lint: test-image
	docker run --rm --init --cpus 4 --memory 8g --memory-swap 8g \
		-e CARGO_BUILD_WARNINGS=deny $(TEST_IMAGE) sh -euc '\
		cargo check --offline --locked --workspace --all-targets; \
		cargo check --offline --locked -p tinyland --no-default-features --all-targets; \
		cargo check --offline --locked -p tinyland --no-default-features --features cua-qualification,crabc-idle --all-targets'

test-image:
	docker build -f Dockerfile.test -t $(TEST_IMAGE) .

bench:
	sh scripts/bench.sh $(BENCH_ARGS)

bench-check:
	sh scripts/bench.sh --check $(BENCH_ARGS)

bench-list:
	sh scripts/bench.sh --list

.PHONY: clean
clean:
	@if test -L ./target || { test -e ./target && ! test -d ./target; }; then \
	  printf '%s\n' 'make clean: ./target must be a local build directory' >&2; exit 1; \
	fi
	rm -rf -- ./target
