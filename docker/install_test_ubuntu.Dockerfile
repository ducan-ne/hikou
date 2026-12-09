FROM ubuntu:22.04 

ARG HIKOU_INSTALL_VERSION

RUN apt-get update && apt-get install -y curl util-linux && rm -rf /var/lib/apt/lists/*


RUN script -q -e -c "/bin/bash -i -c 'HIKOU_INSTALL_VERSION=${HIKOU_INSTALL_VERSION} source <(curl -sSfL https://github.com/ducan-ne/hikou/releases/download/${HIKOU_INSTALL_VERSION}/install.sh)'" /dev/null

RUN script -q -e -c "/bin/bash -i -c 'hikou --version'" /dev/null
