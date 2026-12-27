.PHONY: build run test test-race vet lint smoke docker clean

build:
	Scripts/build.sh

run:
	Scripts/run.sh

test:
	go test ./...

test-race:
	go test -race ./...

# Fails on unformatted files and on go vet findings.
vet:
	test -z "$$(gofmt -l .)"
	go vet ./...

lint:
	go vet ./...

smoke:
	Scripts/smoke.sh

docker:
	docker build -t soundlink/server:latest .

clean:
	rm -rf bin data
