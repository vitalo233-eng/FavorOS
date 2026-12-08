/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
#ifndef _FAVOR_NT_UAPI_H
#define _FAVOR_NT_UAPI_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define FAVOR_NT_SHM_MAGIC   0x574E5431U /* "WNT1" */
#define FAVOR_NT_API_VERSION 1U

#define FAVOR_HIVE_HKLM 0U
#define FAVOR_HIVE_HKCU 1U
#define FAVOR_HIVE_HKCR 2U
#define FAVOR_HIVE_HKU  3U

#define FAVOR_REG_SZ     1U
#define FAVOR_REG_BINARY 3U
#define FAVOR_REG_DWORD  4U
#define FAVOR_REG_QWORD  11U

#define FAVOR_NT_KEY_MAX   256
#define FAVOR_NT_VAL_MAX   128
#define FAVOR_NT_DATA_MAX  512
#define FAVOR_NT_PIPE_NAME 128
#define FAVOR_NT_PIPE_IO   1024

#define FAVOR_PIPE_NONBLOCK (1U << 0)

/* Zero-syscall read-only telemetry page exposed via mmap(/dev/favor_nt) */
struct favor_nt_shm_stats {
	__u32 magic;
	__u32 api_version;
	__u64 reg_entries;
	__u64 reg_lookups;
	__u64 reg_writes;
	__u64 pipe_count;
	__u64 pipe_messages;
	__u64 handles_open;
};

struct favor_nt_reg_op {
	__u32 hive;
	__u32 reg_type;
	__u32 data_len;
	__u32 flags;
	char key_path[FAVOR_NT_KEY_MAX];
	char value_name[FAVOR_NT_VAL_MAX];
	__u8 data[FAVOR_NT_DATA_MAX];
};

struct favor_nt_pipe_open {
	char name[FAVOR_NT_PIPE_NAME];
	__u32 out_handle;
	__u32 flags;
};

struct favor_nt_pipe_io {
	__u32 handle;
	__u32 len;
	__u32 flags;
	__u32 reserved;
	__u8 data[FAVOR_NT_PIPE_IO];
};

struct favor_nt_close_handle {
	__u32 handle;
};

#define FAVOR_NT_IOC_MAGIC 'W'

#define FAVOR_NT_IOC_REG_SET      _IOW(FAVOR_NT_IOC_MAGIC,  0x01, struct favor_nt_reg_op)
#define FAVOR_NT_IOC_REG_GET      _IOWR(FAVOR_NT_IOC_MAGIC, 0x02, struct favor_nt_reg_op)
#define FAVOR_NT_IOC_REG_DEL      _IOW(FAVOR_NT_IOC_MAGIC,  0x03, struct favor_nt_reg_op)
#define FAVOR_NT_IOC_PIPE_CREATE  _IOWR(FAVOR_NT_IOC_MAGIC, 0x10, struct favor_nt_pipe_open)
#define FAVOR_NT_IOC_PIPE_OPEN    _IOWR(FAVOR_NT_IOC_MAGIC, 0x11, struct favor_nt_pipe_open)
#define FAVOR_NT_IOC_PIPE_SEND    _IOWR(FAVOR_NT_IOC_MAGIC, 0x12, struct favor_nt_pipe_io)
#define FAVOR_NT_IOC_PIPE_RECV    _IOWR(FAVOR_NT_IOC_MAGIC, 0x13, struct favor_nt_pipe_io)
#define FAVOR_NT_IOC_CLOSE_HANDLE _IOW(FAVOR_NT_IOC_MAGIC,  0x20, struct favor_nt_close_handle)

#endif /* _FAVOR_NT_UAPI_H */
