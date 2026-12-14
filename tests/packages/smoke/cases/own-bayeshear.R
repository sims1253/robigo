# needs: bayeshear
# The user's own package (github.com/sims1253/bayeshear), in the own
# suite since #488: brms is in its library anyway, and its tests read a
# stored brmsfit rather than fitting. This case attaches it.
suppressPackageStartupMessages(library(bayeshear))
