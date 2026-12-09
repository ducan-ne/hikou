FROM specific-bash-version

ARG HIKOU_INSTALL_VERSION

RUN apt-get update && apt-get install -y curl util-linux && rm -rf /var/lib/apt/lists/*

RUN HIKOU_INSTALL_VERSION=${HIKOU_INSTALL_VERSION} bash -c "curl -sSfL https://github.com/ducan-ne/hikou/releases/download/${HIKOU_INSTALL_VERSION}/install.sh | bash"

RUN script -q -e -c "/bin/bash -i -c 'hikou --version'" /dev/null
