FROM termux/termux-docker:latest

ARG HIKOU_INSTALL_VERSION

RUN script -q -e -c "/data/data/com.termux/files/usr/bin/bash -i -c 'HIKOU_INSTALL_VERSION=${HIKOU_INSTALL_VERSION} source <(curl -sSfL https://github.com/ducan-ne/hikou/releases/download/${HIKOU_INSTALL_VERSION}/install.sh)'" /dev/null

RUN script -q -e -c "/data/data/com.termux/files/usr/bin/bash -i -c 'hikou --version'" /dev/null
