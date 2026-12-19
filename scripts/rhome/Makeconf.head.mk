## robigo: GNU R 4.6.2's etc/Makeconf, configured for robigo by
## scripts/rt-home.sh (scripts/rhome/Makeconf.vars), with what configure
## finds about the toolchain found again on the machine that reads this
## file: R_HOME/bin/robigo-probe, once per make for each such variable that
## make expands. The compilers (CC, CXX, FC in the environment, else gcc,
## g++, gfortran or the next on PATH), Fortran's libraries, BLAS, LAPACK and
## OpenMP are the installing machine's. Override them as in GNU R:
## R_HOME/etc/Makevars.site, ~/.R/Makevars (R_MAKEVARS_SITE,
## R_MAKEVARS_USER). See docs/distribution.md, Installing packages.
##
## The compilers the environment names (configure's CC, CXX and FC), taken
## here, before this file defines its own: make exports a variable that came
## from the environment with the makefile's value, to $(shell) too, so the
## probe would otherwise see this file's CXX (made of CXX20, the probe's own
## answer) and not the compiler it was given. R CMD INSTALL runs a package's
## configure with CC, CXX ... set to R CMD config's values (tools' install.R).
## Each probe gets them on its command line (empty when not given).
robigo_sq = '$(subst ','\'',$(1))'
robigo_given := $(foreach v,CC CXX FC,$(v)=$(call robigo_sq,$(if $(filter environment%,$(origin $(v))),$(value $(v)))))
robigo_probe = $(if $(filter undefined,$(origin robigo_probe_$(1))),$(eval robigo_probe_$(1) := $(shell $(robigo_given) $(SHELL) "$(R_HOME)/bin/robigo-probe" $(1))))$(robigo_probe_$(1))

