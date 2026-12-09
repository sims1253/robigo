## robigo: GNU R 4.6.2's etc/Makeconf, configured for robigo by
## scripts/rt-home.sh (scripts/rhome/Makeconf.vars), with what configure
## finds about the toolchain found again on the machine that reads this
## file: R_HOME/bin/robigo-probe, once per make for each such variable that
## make expands. The compilers (CC, CXX, FC in the environment, else gcc,
## g++, gfortran or the next on PATH), Fortran's libraries, BLAS, LAPACK and
## OpenMP are the installing machine's. Override them as in GNU R:
## R_HOME/etc/Makevars.site, ~/.R/Makevars (R_MAKEVARS_SITE,
## R_MAKEVARS_USER). See docs/distribution.md, Installing packages.
robigo_probe = $(if $(filter undefined,$(origin robigo_probe_$(1))),$(eval robigo_probe_$(1) := $(shell $(SHELL) "$(R_HOME)/bin/robigo-probe" $(1))))$(robigo_probe_$(1))

