# syntax=docker/dockerfile:1
# ---------------------------------------------------------------------------
# SoundLink server: static Go binary + yt-dlp for source extraction.
# Multi-stage; the final image is slim and non-root.
# ---------------------------------------------------------------------------
FROM golang:1.27-alpine AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .
RUN CGO_ENABLED=0 GOOS=linux go build -trimpath -ldflags "-s -w" -o /out/soundlink-server ./cmd/server

FROM python:3.12-alpine AS final
RUN apk add --no-cache ca-certificates tzdata ffmpeg \
 && pip install --no-cache-dir "yt-dlp[default]" \
 && adduser -D -u 10001 soundlink \
 && mkdir -p /data \
 && chown soundlink:soundlink /data
COPY --from=build /out/soundlink-server /usr/local/bin/soundlink-server
ENV SL_ADDR=:8090 \
    SL_DATA_DIR=/data \
    SL_YTDLP_PATH=/usr/local/bin/yt-dlp
VOLUME /data
EXPOSE 8090
USER soundlink
WORKDIR /data
HEALTHCHECK --interval=30s --timeout=5s CMD wget -qO- http://127.0.0.1:8090/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/soundlink-server"]
