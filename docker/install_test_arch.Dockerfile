FROM archlinux:latest

ARG HIKOU_INSTALL_VERSION

RUN pacman -Syu --noconfirm && \
    pacman -S --noconfirm curl bash tar util-linux

RUN script -q -e -c "/bin/bash -i -c 'HIKOU_INSTALL_VERSION=${HIKOU_INSTALL_VERSION} source <(curl -sSfL https://github.com/ducan-ne/hikou/releases/download/${HIKOU_INSTALL_VERSION}/install.sh)'" /dev/null

# Run bash interactively to load hikou and test that it doesn't crash/fail on Arch Linux's strict dynamic linking environment
RUN script -q -e -c "/bin/bash -i -c 'hikou --version'" /dev/null
