RNGkind("default", "default", "default"); set.seed(1); options(warn = 1)
library(tools)
### Name: licensetools
### Title: License Tools
### Aliases: analyze_license

### ** Examples

## Examples from section 'Licensing' of 'Writing R Extensions':
analyze_license("GPL-2")
analyze_license("LGPL (>= 2.0, < 3) | Mozilla Public License")
analyze_license("GPL-2 | file LICENCE")
analyze_license("GPL (>= 2) | BSD_3_clause + file LICENSE")
analyze_license("Artistic-2.0 | AGPL-3 + file LICENSE")



