/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
#ifndef _WINOS_NT_UAPI_H
#define _WINOS_NT_UAPI_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define WINOS_NT_SHM_MAGIC   0x574E5431U /* "WNT1" */
#define WINOS_NT_API_VERSION 1U

#define WINOS_HIVE_HKLM 0U
#define WINOS_HIVE_HKCU 1U
#define WINOS_HIVE_HKCR 2U
#define WINOS_HIVE_HKU  3U

#define WINOS_REG_SZ     1U
#define WINOS_REG_BINARY 3U
#define WINOS_REG_DWORD  4U
#define WINOS_REG_QWORD  11U

#define WINOS_NT_KEY_MAX   256
#define WINOS_NT_VAL_MAX   128
#define WINOS_NT_DATA_MAX  512
#define WINOS_NT_PIPE_NAME 128
#define WINOS_NT_PIPE_IO   1024

#define WINOS_PIPE_NONBLOCK (1U << 0)

/* Zero-syscall read-only telemetry page exposed via mmap(/dev/winos_nt) */
struct winos_nt_shm_stats {
	__u32 magic;
	__u32 api_version;
	__u64 reg_entries;
	__u64 reg_lookups;
	__u64 reg_writes;
	__u64 pipe_count;
	__u64 pipe_messages;
	__u64 handles_open;
};

struct winos_nt_reg_op {
	__u32 hive;
	__u32 reg_type;
	__u32 data_len;
	__u32 flags;
	char key_path[WINOS_NT_KEY_MAX];
	char value_name[WINOS_NT_VAL_MAX];
	__u8 data[WINOS_NT_DATA_MAX];
};

struct winos_nt_pipe_open {
	char name[WINOS_NT_PIPE_NAME];
	__u32 out_handle;
	__u32 flags;
};

struct winos_nt_pipe_io {
	__u32 handle;
	__u32 len;
	__u32 flags;
	__u32 reserved;
	__u8 data[WINOS_NT_PIPE_IO];
};

struct winos_nt_close_handle {
	__u32 handle;
};

#define WINOS_NT_IOC_MAGIC 'W'

#define WINOS_NT_IOC_REG_SET      _IOW(WINOS_NT_IOC_MAGIC,  0x01, struct winos_nt_reg_op)
#define WINOS_NT_IOC_REG_GET      _IOWR(WINOS_NT_IOC_MAGIC, 0x02, struct winos_nt_reg_op)
#define WINOS_NT_IOC_REG_DEL      _IOW(WINOS_NT_IOC_MAGIC,  0x03, struct winos_nt_reg_op)
#define WINOS_NT_IOC_PIPE_CREATE  _IOWR(WINOS_NT_IOC_MAGIC, 0x10, struct winos_nt_pipe_open)
#define WINOS_NT_IOC_PIPE_OPEN    _IOWR(WINOS_NT_IOC_MAGIC, 0x11, struct winos_nt_pipe_open)
#define WINOS_NT_IOC_PIPE_SEND    _IOWR(WINOS_NT_IOC_MAGIC, 0x12, struct winos_nt_pipe_io)
#define WINOS_NT_IOC_PIPE_RECV    _IOWR(WINOS_NT_IOC_MAGIC, 0x13, struct winos_nt_pipe_io)
#define WINOS_NT_IOC_CLOSE_HANDLE _IOW(WINOS_NT_IOC_MAGIC,  0x20, struct winos_nt_close_handle)

#endif /* _WINOS_NT_UAPI_H */
