APP     := img-server
VERSION ?= v1.2.0
CARGO   ?= cargo
PYTHON  ?= python3
COMPOSE  = docker compose -f compose.yaml -f compose.dev.yaml

.PHONY: build run test test-race fmt lint check docker-build up deploy down logs release-check clean

build:
	$(CARGO) build --release --locked --bin $(APP)

run:
	$(CARGO) run --bin $(APP)

test:
	$(CARGO) test --bin $(APP)

test-race:
	$(CARGO) test --release --bin $(APP)

fmt:
	$(CARGO) fmt

lint:
	$(CARGO) clippy --bin $(APP) -- -D warnings

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --bin $(APP) -- -D warnings
	$(CARGO) test --bin $(APP)

docker-build:
	$(COMPOSE) build

# 本地开发：允许从源码构建镜像并写入 ./uploads。
up:
	@mkdir -p uploads
	$(COMPOSE) up -d --build

# 生产部署：只拉取 GHCR 上已发布的固定版本镜像，禁止本地构建。
deploy:
	docker compose pull
	docker compose up -d

down:
	$(COMPOSE) down

logs:
	$(COMPOSE) logs -f --tail=100

release-check:
	$(PYTHON) scripts/check_release_version.py --version $(VERSION)

clean:
	$(CARGO) clean
