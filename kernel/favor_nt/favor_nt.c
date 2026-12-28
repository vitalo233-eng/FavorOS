// SPDX-License-Identifier: GPL-2.0
/*
 * favor_nt.c — Native Linux kernel accelerator for hot NT primitives (/dev/favor_nt)
 *
 * Moves latency-critical Windows primitives out of single-threaded userspace
 * RPC daemons directly into the Linux kernel (alongside ntsync and binfmt_pe):
 *   1. Case-insensitive in-kernel NT Registry hive cache (rwsem + hash table).
 *   2. Fast in-kernel NT Named Pipes / IPC ring buffers with waitqueues.
 *   3. Per-process IDR NT handle table with automatic crash cleanup on release().
 *   4. Zero-syscall read-only mmap() telemetry page for monitoring and diagnostics.
 */

#include <linux/atomic.h>
#include <linux/ctype.h>
#include <linux/fs.h>
#include <linux/hashtable.h>
#include <linux/idr.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/kref.h>
#include <linux/miscdevice.h>
#include <linux/mm.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/rwsem.h>
#include <linux/sched.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/wait.h>

#include "favor_nt_uapi.h"

#define REG_HASH_BITS 10
#define PIPE_RING_CAP 4096
/* Caps on what unprivileged callers can make the kernel keep (about 16 MiB and 5 MiB). */
#define FAVOR_NT_REG_MAX   16384
#define FAVOR_NT_PIPES_MAX 1024

struct favor_reg_entry {
	struct hlist_node hnode;
	u32 hive;
	u32 reg_type;
	u32 data_len;
	char key_path[FAVOR_NT_KEY_MAX];
	char value_name[FAVOR_NT_VAL_MAX];
	u8 data[FAVOR_NT_DATA_MAX];
};

struct favor_nt_pipe {
	struct list_head list;
	struct kref refcount;
	struct mutex lock;
	wait_queue_head_t read_wq;
	wait_queue_head_t write_wq;
	char name[FAVOR_NT_PIPE_NAME];
	u8 ring[PIPE_RING_CAP];
	u32 head;
	u32 tail;
	u32 used;
	u32 handles;	/* open handles; the pipe goes away with the last one (pipe_list_lock) */
	bool unlinked;
};

struct favor_nt_ctx {
	struct mutex handle_lock;
	struct idr handles;
};

static DEFINE_HASHTABLE(reg_htable, REG_HASH_BITS);
static DECLARE_RWSEM(reg_rwsem);
static unsigned int reg_count;	/* reg_rwsem */

static LIST_HEAD(pipe_list);
static DEFINE_MUTEX(pipe_list_lock);
static unsigned int pipe_total;	/* pipe_list_lock */

static struct favor_nt_shm_stats *shm_stats;

static u32 fnv1a_ci_step(u32 h, const char *s, size_t max_len)
{
	size_t i;

	for (i = 0; i < max_len && s[i] != '\0'; i++) {
		unsigned char c = (unsigned char)tolower((unsigned char)s[i]);

		h ^= c;
		h *= 16777619U;
	}
	return h;
}

static u32 reg_hash_key(u32 hive, const char *key_path, const char *value_name)
{
	u32 h = 2166136261U ^ hive;

	h = fnv1a_ci_step(h, key_path, FAVOR_NT_KEY_MAX);
	h ^= 0x5CU;
	h *= 16777619U;
	h = fnv1a_ci_step(h, value_name, FAVOR_NT_VAL_MAX);
	return h;
}

static bool reg_entry_matches(const struct favor_reg_entry *e,
			      u32 hive, const char *key_path, const char *value_name)
{
	return e->hive == hive &&
	       strncasecmp(e->key_path, key_path, FAVOR_NT_KEY_MAX) == 0 &&
	       strncasecmp(e->value_name, value_name, FAVOR_NT_VAL_MAX) == 0;
}

static int favor_reg_set_kernel(u32 hive, const char *key_path,
				const char *value_name, u32 reg_type,
				const void *data, u32 data_len)
{
	struct favor_reg_entry *e;
	u32 hash;

	if (hive > FAVOR_HIVE_HKU || data_len > FAVOR_NT_DATA_MAX)
		return -EINVAL;

	hash = reg_hash_key(hive, key_path, value_name);

	down_write(&reg_rwsem);
	hash_for_each_possible(reg_htable, e, hnode, hash) {
		if (reg_entry_matches(e, hive, key_path, value_name)) {
			e->reg_type = reg_type;
			e->data_len = data_len;
			if (data_len)
				memcpy(e->data, data, data_len);
			if (shm_stats)
				WRITE_ONCE(shm_stats->reg_writes,
					   READ_ONCE(shm_stats->reg_writes) + 1);
			up_write(&reg_rwsem);
			return 0;
		}
	}

	if (reg_count >= FAVOR_NT_REG_MAX) {
		up_write(&reg_rwsem);
		return -ENOSPC;
	}
	e = kzalloc(sizeof(*e), GFP_KERNEL);
	if (!e) {
		up_write(&reg_rwsem);
		return -ENOMEM;
	}
	reg_count++;

	e->hive = hive;
	e->reg_type = reg_type;
	e->data_len = data_len;
	strscpy(e->key_path, key_path, sizeof(e->key_path));
	strscpy(e->value_name, value_name, sizeof(e->value_name));
	if (data_len)
		memcpy(e->data, data, data_len);

	hash_add(reg_htable, &e->hnode, hash);
	if (shm_stats) {
		WRITE_ONCE(shm_stats->reg_entries, READ_ONCE(shm_stats->reg_entries) + 1);
		WRITE_ONCE(shm_stats->reg_writes, READ_ONCE(shm_stats->reg_writes) + 1);
	}
	up_write(&reg_rwsem);
	return 0;
}

static int favor_reg_get_kernel(struct favor_nt_reg_op *op)
{
	struct favor_reg_entry *e;
	u32 hash;
	int ret = -ENOENT;

	if (op->hive > FAVOR_HIVE_HKU)
		return -EINVAL;

	op->key_path[FAVOR_NT_KEY_MAX - 1] = '\0';
	op->value_name[FAVOR_NT_VAL_MAX - 1] = '\0';
	hash = reg_hash_key(op->hive, op->key_path, op->value_name);

	down_read(&reg_rwsem);
	hash_for_each_possible(reg_htable, e, hnode, hash) {
		if (reg_entry_matches(e, op->hive, op->key_path, op->value_name)) {
			op->reg_type = e->reg_type;
			op->data_len = e->data_len;
			if (e->data_len)
				memcpy(op->data, e->data, e->data_len);
			ret = 0;
			break;
		}
	}
	if (shm_stats)
		WRITE_ONCE(shm_stats->reg_lookups, READ_ONCE(shm_stats->reg_lookups) + 1);
	up_read(&reg_rwsem);
	return ret;
}

static int favor_reg_del_kernel(struct favor_nt_reg_op *op)
{
	struct favor_reg_entry *e;
	struct hlist_node *tmp;
	u32 hash;
	int ret = -ENOENT;

	if (op->hive > FAVOR_HIVE_HKU)
		return -EINVAL;

	op->key_path[FAVOR_NT_KEY_MAX - 1] = '\0';
	op->value_name[FAVOR_NT_VAL_MAX - 1] = '\0';
	hash = reg_hash_key(op->hive, op->key_path, op->value_name);

	down_write(&reg_rwsem);
	hash_for_each_possible_safe(reg_htable, e, tmp, hnode, hash) {
		if (reg_entry_matches(e, op->hive, op->key_path, op->value_name)) {
			hash_del(&e->hnode);
			kfree(e);
			if (reg_count > 0)
				reg_count--;
			if (shm_stats && READ_ONCE(shm_stats->reg_entries) > 0)
				WRITE_ONCE(shm_stats->reg_entries,
					   READ_ONCE(shm_stats->reg_entries) - 1);
			ret = 0;
			break;
		}
	}
	up_write(&reg_rwsem);
	return ret;
}

/* ---------- Named Pipes (Fast In-Kernel NT IPC) ---------- */

static void pipe_release_kref(struct kref *ref)
{
	struct favor_nt_pipe *pipe = container_of(ref, struct favor_nt_pipe, refcount);

	kfree(pipe);
}

/* Drops one handle; the last one takes the pipe off the list, as NT does with named pipes. */
static void pipe_handle_put(struct favor_nt_pipe *pipe)
{
	bool last = false;

	mutex_lock(&pipe_list_lock);
	if (pipe->handles > 0)
		pipe->handles--;
	if (pipe->handles == 0 && !pipe->unlinked) {
		pipe->unlinked = true;
		list_del(&pipe->list);
		if (pipe_total > 0)
			pipe_total--;
		if (shm_stats && READ_ONCE(shm_stats->pipe_count) > 0)
			WRITE_ONCE(shm_stats->pipe_count,
				   READ_ONCE(shm_stats->pipe_count) - 1);
		last = true;
	}
	mutex_unlock(&pipe_list_lock);
	if (last)
		kref_put(&pipe->refcount, pipe_release_kref); /* list reference */
	kref_put(&pipe->refcount, pipe_release_kref); /* handle reference */
}

static struct favor_nt_pipe *find_pipe_locked(const char *name)
{
	struct favor_nt_pipe *p;

	list_for_each_entry(p, &pipe_list, list) {
		if (!p->unlinked && strncasecmp(p->name, name, FAVOR_NT_PIPE_NAME) == 0)
			return p;
	}
	return NULL;
}

static int ctx_alloc_handle(struct favor_nt_ctx *ctx, struct favor_nt_pipe *pipe)
{
	int id;

	mutex_lock(&ctx->handle_lock);
	id = idr_alloc(&ctx->handles, pipe, 1, 65535, GFP_KERNEL);
	mutex_unlock(&ctx->handle_lock);

	if (id >= 0 && shm_stats)
		WRITE_ONCE(shm_stats->handles_open, READ_ONCE(shm_stats->handles_open) + 1);
	return id;
}

static struct favor_nt_pipe *ctx_get_pipe(struct favor_nt_ctx *ctx, u32 handle)
{
	struct favor_nt_pipe *pipe;

	mutex_lock(&ctx->handle_lock);
	pipe = idr_find(&ctx->handles, handle);
	if (pipe)
		kref_get(&pipe->refcount);
	mutex_unlock(&ctx->handle_lock);
	return pipe;
}

static int favor_pipe_create_or_open(struct favor_nt_ctx *ctx,
				     struct favor_nt_pipe_open *req, bool create)
{
	struct favor_nt_pipe *pipe;
	int handle;

	req->name[FAVOR_NT_PIPE_NAME - 1] = '\0';
	if (req->name[0] == '\0')
		return -EINVAL;

	mutex_lock(&pipe_list_lock);
	pipe = find_pipe_locked(req->name);
	if (create) {
		if (pipe) {
			mutex_unlock(&pipe_list_lock);
			return -EEXIST;
		}
		if (pipe_total >= FAVOR_NT_PIPES_MAX) {
			mutex_unlock(&pipe_list_lock);
			return -ENOSPC;
		}
		pipe = kzalloc(sizeof(*pipe), GFP_KERNEL);
		if (!pipe) {
			mutex_unlock(&pipe_list_lock);
			return -ENOMEM;
		}
		pipe_total++;
		kref_init(&pipe->refcount); /* list reference */
		mutex_init(&pipe->lock);
		init_waitqueue_head(&pipe->read_wq);
		init_waitqueue_head(&pipe->write_wq);
		strscpy(pipe->name, req->name, sizeof(pipe->name));
		list_add_tail(&pipe->list, &pipe_list);
		if (shm_stats)
			WRITE_ONCE(shm_stats->pipe_count,
				   READ_ONCE(shm_stats->pipe_count) + 1);
	} else {
		if (!pipe) {
			mutex_unlock(&pipe_list_lock);
			return -ENOENT;
		}
	}
	kref_get(&pipe->refcount); /* handle reference */
	pipe->handles++;
	mutex_unlock(&pipe_list_lock);

	handle = ctx_alloc_handle(ctx, pipe);
	if (handle < 0) {
		pipe_handle_put(pipe);
		return handle;
	}

	req->out_handle = (u32)handle;
	return 0;
}

static int favor_pipe_send(struct favor_nt_ctx *ctx, struct favor_nt_pipe_io *io)
{
	struct favor_nt_pipe *pipe;
	u32 to_write, i;
	int ret = 0;

	if (io->len == 0 || io->len > FAVOR_NT_PIPE_IO)
		return -EINVAL;

	pipe = ctx_get_pipe(ctx, io->handle);
	if (!pipe)
		return -EBADF;

	if (io->flags & FAVOR_PIPE_NONBLOCK) {
		mutex_lock(&pipe->lock);
		if (PIPE_RING_CAP - pipe->used < io->len) {
			mutex_unlock(&pipe->lock);
			kref_put(&pipe->refcount, pipe_release_kref);
			return -EAGAIN;
		}
	} else {
		ret = wait_event_interruptible(pipe->write_wq, ({
			bool ready;

			mutex_lock(&pipe->lock);
			ready = (PIPE_RING_CAP - pipe->used >= io->len);
			if (!ready)
				mutex_unlock(&pipe->lock);
			ready;
		}));
		if (ret) {
			kref_put(&pipe->refcount, pipe_release_kref);
			return ret;
		}
	}

	to_write = io->len;
	for (i = 0; i < to_write; i++) {
		pipe->ring[pipe->tail] = io->data[i];
		pipe->tail = (pipe->tail + 1) % PIPE_RING_CAP;
	}
	pipe->used += to_write;
	if (shm_stats)
		WRITE_ONCE(shm_stats->pipe_messages,
			   READ_ONCE(shm_stats->pipe_messages) + 1);
	mutex_unlock(&pipe->lock);

	wake_up_interruptible(&pipe->read_wq);
	kref_put(&pipe->refcount, pipe_release_kref);
	return 0;
}

static int favor_pipe_recv(struct favor_nt_ctx *ctx, struct favor_nt_pipe_io *io)
{
	struct favor_nt_pipe *pipe;
	u32 to_read, i;
	int ret = 0;

	if (io->len == 0 || io->len > FAVOR_NT_PIPE_IO)
		return -EINVAL;

	pipe = ctx_get_pipe(ctx, io->handle);
	if (!pipe)
		return -EBADF;

	if (io->flags & FAVOR_PIPE_NONBLOCK) {
		mutex_lock(&pipe->lock);
		if (pipe->used == 0) {
			mutex_unlock(&pipe->lock);
			kref_put(&pipe->refcount, pipe_release_kref);
			return -EAGAIN;
		}
	} else {
		ret = wait_event_interruptible(pipe->read_wq, ({
			bool ready;

			mutex_lock(&pipe->lock);
			ready = (pipe->used > 0);
			if (!ready)
				mutex_unlock(&pipe->lock);
			ready;
		}));
		if (ret) {
			kref_put(&pipe->refcount, pipe_release_kref);
			return ret;
		}
	}

	to_read = min(io->len, pipe->used);
	for (i = 0; i < to_read; i++) {
		io->data[i] = pipe->ring[pipe->head];
		pipe->head = (pipe->head + 1) % PIPE_RING_CAP;
	}
	pipe->used -= to_read;
	io->len = to_read;
	mutex_unlock(&pipe->lock);

	wake_up_interruptible(&pipe->write_wq);
	kref_put(&pipe->refcount, pipe_release_kref);
	return 0;
}

static int favor_close_handle(struct favor_nt_ctx *ctx, u32 handle)
{
	struct favor_nt_pipe *pipe;

	mutex_lock(&ctx->handle_lock);
	pipe = idr_remove(&ctx->handles, handle);
	mutex_unlock(&ctx->handle_lock);

	if (!pipe)
		return -EBADF;

	if (shm_stats && READ_ONCE(shm_stats->handles_open) > 0)
		WRITE_ONCE(shm_stats->handles_open,
			   READ_ONCE(shm_stats->handles_open) - 1);
	pipe_handle_put(pipe);
	return 0;
}

/* ---------- Character Device Operations (/dev/favor_nt) ---------- */

static int favor_nt_open(struct inode *inode, struct file *file)
{
	struct favor_nt_ctx *ctx = kzalloc(sizeof(*ctx), GFP_KERNEL);

	if (!ctx)
		return -ENOMEM;

	mutex_init(&ctx->handle_lock);
	idr_init(&ctx->handles);
	file->private_data = ctx;
	return 0;
}

static int favor_nt_release(struct inode *inode, struct file *file)
{
	struct favor_nt_ctx *ctx = file->private_data;
	struct favor_nt_pipe *pipe;
	int id;

	if (!ctx)
		return 0;

	mutex_lock(&ctx->handle_lock);
	idr_for_each_entry(&ctx->handles, pipe, id) {
		if (shm_stats && READ_ONCE(shm_stats->handles_open) > 0)
			WRITE_ONCE(shm_stats->handles_open,
				   READ_ONCE(shm_stats->handles_open) - 1);
		pipe_handle_put(pipe);
	}
	idr_destroy(&ctx->handles);
	mutex_unlock(&ctx->handle_lock);
	kfree(ctx);
	return 0;
}

static int favor_nt_mmap(struct file *file, struct vm_area_struct *vma)
{
	unsigned long size = vma->vm_end - vma->vm_start;
	unsigned long pfn;

	if (!shm_stats || size > PAGE_SIZE || vma->vm_pgoff != 0)
		return -EINVAL;

	/* Strictly read-only zero-syscall telemetry page */
	if (vma->vm_flags & VM_WRITE)
		return -EPERM;
	/* ...and stays so: no mprotect(PROT_WRITE) later. */
	vm_flags_clear(vma, VM_MAYWRITE);

	pfn = page_to_pfn(virt_to_page(shm_stats));
	return remap_pfn_range(vma, vma->vm_start, pfn, size, vma->vm_page_prot);
}

static long favor_nt_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	struct favor_nt_ctx *ctx = file->private_data;
	void __user *uarg = (void __user *)arg;
	int ret;

	switch (cmd) {
	case FAVOR_NT_IOC_REG_SET: {
		struct favor_nt_reg_op *op = memdup_user(uarg, sizeof(*op));

		if (IS_ERR(op))
			return PTR_ERR(op);
		op->key_path[FAVOR_NT_KEY_MAX - 1] = '\0';
		op->value_name[FAVOR_NT_VAL_MAX - 1] = '\0';
		ret = favor_reg_set_kernel(op->hive, op->key_path, op->value_name,
					   op->reg_type, op->data, op->data_len);
		kfree(op);
		return ret;
	}
	case FAVOR_NT_IOC_REG_GET: {
		struct favor_nt_reg_op *op = memdup_user(uarg, sizeof(*op));

		if (IS_ERR(op))
			return PTR_ERR(op);
		ret = favor_reg_get_kernel(op);
		if (!ret && copy_to_user(uarg, op, sizeof(*op)))
			ret = -EFAULT;
		kfree(op);
		return ret;
	}
	case FAVOR_NT_IOC_REG_DEL: {
		struct favor_nt_reg_op *op = memdup_user(uarg, sizeof(*op));

		if (IS_ERR(op))
			return PTR_ERR(op);
		ret = favor_reg_del_kernel(op);
		kfree(op);
		return ret;
	}
	case FAVOR_NT_IOC_PIPE_CREATE:
	case FAVOR_NT_IOC_PIPE_OPEN: {
		struct favor_nt_pipe_open req;

		if (copy_from_user(&req, uarg, sizeof(req)))
			return -EFAULT;
		ret = favor_pipe_create_or_open(ctx, &req,
						cmd == FAVOR_NT_IOC_PIPE_CREATE);
		if (!ret && copy_to_user(uarg, &req, sizeof(req)))
			ret = -EFAULT;
		return ret;
	}
	case FAVOR_NT_IOC_PIPE_SEND: {
		struct favor_nt_pipe_io *io = memdup_user(uarg, sizeof(*io));

		if (IS_ERR(io))
			return PTR_ERR(io);
		ret = favor_pipe_send(ctx, io);
		kfree(io);
		return ret;
	}
	case FAVOR_NT_IOC_PIPE_RECV: {
		struct favor_nt_pipe_io *io = memdup_user(uarg, sizeof(*io));

		if (IS_ERR(io))
			return PTR_ERR(io);
		ret = favor_pipe_recv(ctx, io);
		if (!ret && copy_to_user(uarg, io, sizeof(*io)))
			ret = -EFAULT;
		kfree(io);
		return ret;
	}
	case FAVOR_NT_IOC_CLOSE_HANDLE: {
		struct favor_nt_close_handle req;

		if (copy_from_user(&req, uarg, sizeof(req)))
			return -EFAULT;
		return favor_close_handle(ctx, req.handle);
	}
	default:
		return -ENOTTY;
	}
}

static const struct file_operations favor_nt_fops = {
	.owner          = THIS_MODULE,
	.open           = favor_nt_open,
	.release        = favor_nt_release,
	.unlocked_ioctl = favor_nt_ioctl,
	.mmap           = favor_nt_mmap,
};

static struct miscdevice favor_nt_dev = {
	.minor = MISC_DYNAMIC_MINOR,
	.name  = "favor_nt",
	.fops  = &favor_nt_fops,
	.mode  = 0660,	/* favor-init gives the group to the desktop user */
};

static void seed_default_registry(void)
{
	static const char prod[] = "FavorOS 11 (Linux NT Kernel)";
	static const char ver[]  = "0.3.0";
	static const char kern[] = "linux-ntsync-favor_nt";
	static const char path[] = "C:\\Windows\\System32;C:\\Windows;C:\\Program Files";

	favor_reg_set_kernel(FAVOR_HIVE_HKLM,
			     "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
			     "ProductName", FAVOR_REG_SZ, prod, sizeof(prod));
	favor_reg_set_kernel(FAVOR_HIVE_HKLM,
			     "SOFTWARE\\FavorOS", "Version",
			     FAVOR_REG_SZ, ver, sizeof(ver));
	favor_reg_set_kernel(FAVOR_HIVE_HKLM,
			     "SYSTEM\\CurrentControlSet\\Control\\Session Manager",
			     "FavorOSKernel", FAVOR_REG_SZ, kern, sizeof(kern));
	favor_reg_set_kernel(FAVOR_HIVE_HKCU,
			     "Environment", "Path",
			     FAVOR_REG_SZ, path, sizeof(path));
}

static int __init favor_nt_init(void)
{
	int ret;

	shm_stats = (struct favor_nt_shm_stats *)get_zeroed_page(GFP_KERNEL);
	if (!shm_stats)
		return -ENOMEM;

	shm_stats->magic = FAVOR_NT_SHM_MAGIC;
	shm_stats->api_version = FAVOR_NT_API_VERSION;

	seed_default_registry();

	ret = misc_register(&favor_nt_dev);
	if (ret) {
		free_page((unsigned long)shm_stats);
		shm_stats = NULL;
		return ret;
	}

	pr_info("favor_nt: registered /dev/favor_nt (NT registry cache, named pipes, zero-syscall mmap stats)\n");
	return 0;
}

static void __exit favor_nt_exit(void)
{
	struct favor_reg_entry *e;
	struct hlist_node *tmp;
	struct favor_nt_pipe *p, *ptmp;
	int bkt;

	misc_deregister(&favor_nt_dev);

	down_write(&reg_rwsem);
	hash_for_each_safe(reg_htable, bkt, tmp, e, hnode) {
		hash_del(&e->hnode);
		kfree(e);
	}
	up_write(&reg_rwsem);

	mutex_lock(&pipe_list_lock);
	list_for_each_entry_safe(p, ptmp, &pipe_list, list) {
		p->unlinked = true;
		list_del(&p->list);
		kref_put(&p->refcount, pipe_release_kref);
	}
	mutex_unlock(&pipe_list_lock);

	if (shm_stats) {
		free_page((unsigned long)shm_stats);
		shm_stats = NULL;
	}

	pr_info("favor_nt: unloaded /dev/favor_nt cleanly\n");
}

module_init(favor_nt_init);
module_exit(favor_nt_exit);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("FavorOS Project");
MODULE_DESCRIPTION("In-kernel NT Registry, Named Pipes IPC, and zero-syscall telemetry for FavorOS");
