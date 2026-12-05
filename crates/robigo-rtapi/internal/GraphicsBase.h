/* robigo's GraphicsBase.h for GNU R's base-package natives (docs/g3.md §10):
 * includes GNU R's GraphicsBase.h, then redirects baseRegisterIndex to the
 * isolate-local getter (L6). */
#ifndef ROBIGO_NATIVES_GRAPHICSBASE_H_
#define ROBIGO_NATIVES_GRAPHICSBASE_H_

#include_next <GraphicsBase.h>

int *robigo_rtapi_baseRegisterIndex(void);
#define baseRegisterIndex (*robigo_rtapi_baseRegisterIndex())

#endif /* ROBIGO_NATIVES_GRAPHICSBASE_H_ */
