.PHONY: patch-db-test
patch-db-test:
	cargo test --profile unit-test -p patch-db -p json-patch -p json-ptr --locked
