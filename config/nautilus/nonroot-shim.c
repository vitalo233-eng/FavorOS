/* LD_PRELOAD for Nautilus only: it refuses to start when geteuid() == 0, and the WiLi session
 * runs as root. Real permissions are still checked by the kernel with the real uid. */
#include <sys/types.h>
uid_t geteuid(void) { return 1000; }
uid_t getuid(void) { return 1000; }
