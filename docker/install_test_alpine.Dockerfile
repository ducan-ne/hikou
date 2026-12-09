FROM alpine:latest

ARG HIKOU_INSTALL_VERSION

RUN apk add --no-cache gcc bash curl util-linux

RUN script -q -e -c "bash -i -c 'HIKOU_INSTALL_VERSION=${HIKOU_INSTALL_VERSION} source <(curl -sSfL https://github.com/ducan-ne/hikou/releases/download/${HIKOU_INSTALL_VERSION}/install.sh)'" /dev/null

RUN script -q -e -c "bash -i -c 'hikou --version'" /dev/null
