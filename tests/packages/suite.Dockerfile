# robigo-packages:4.6.2: the package suite's oracle on GNU R 4.6.2. The
# source-built oracle image (robigo-oracle:4.6.2 locally, the CI image's
# oracle-4.6.2 target in CI: .github/ci-image/oracle.Dockerfile) with the
# system libraries of apt.txt, which the pinned packages are built against
# from source for GNU R and robigo alike, and the pinned test servers.
#   scripts/package-suite.py builds it on demand (in_oracle); CI's
#   `packages` target is the same file (scripts/ci-image.sh).
# tests/packages/Dockerfile is the historical 4.5.0 oracle (Debian's
# r-base-core and PPM binaries), kept for the 4.5.0 recordings.
ARG ORACLE=robigo-oracle:4.6.2
FROM ${ORACLE}
ARG DEBIAN_FRONTEND=noninteractive
# the definition's hash and the oracle's image id (package-suite.py rebuilds
# when either changes)
ARG SUITE_ID=
LABEL robigo.packages=$SUITE_ID
COPY apt.txt /tmp/robigo-packages/apt.txt
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends $(sed -e 's/#.*//' /tmp/robigo-packages/apt.txt) > /dev/null \
 && rm -rf /var/lib/apt/lists/* /tmp/robigo-packages \
 && test "$(Rscript -e 'cat(format(getRversion()))')" = 4.6.2
# .github/actions/setup and package-suite skip their installs when this says so.
RUN echo packages > /etc/robigo-ci-image
