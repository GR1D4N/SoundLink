.PHONY: build run test vet smoke docker clean

build:
	Scripts/build.sh

run:
	Scripts/run.sh

test:
	go test ./...

vet:
	go vet ./...
	gofmt -l .

smoke:
	Scripts/smoke.sh

docker:
	docker build -t soundlink/server:latest .

clean:
	rm -rf bin data
