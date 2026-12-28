// SPDX-License-Identifier: GPL-2.0
/*
 * binfmt_pe.c — Native Linux kernel binary format handler for Windows PE (.exe)
 *
 * Unlike generic binfmt_misc (which only matches 2 bytes "MZ"), this module
 * verifies the actual Windows PE\0\0 signature at e_lfanew before dispatching
 * transparently to the FavorOS userspace executor (/usr/bin/favor-exec).
 */

#include <linux/binfmts.h>
#include <linux/errno.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/version.h>
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 12, 0)
#include <linux/unaligned.h>
#else
#include <asm/unaligned.h>
#endif

#define PE_DOS_MAGIC_0 'M'
#define PE_DOS_MAGIC_1 'Z'
#define PE_LFANEW_OFF  0x3C
#define PE_MAX_LFANEW  (64 * 1024)

static char *interp = "/usr/bin/favor-exec";
module_param(interp, charp, 0644);
MODULE_PARM_DESC(interp, "Path to the FavorOS PE executor binary (default: /usr/bin/favor-exec)");

static bool verify_pe_signature(struct linux_binprm *bprm)
{
	u32 pe_off;
	u8 sig[4];
	loff_t pos;
	ssize_t n;

	if (bprm->buf[0] != PE_DOS_MAGIC_0 || bprm->buf[1] != PE_DOS_MAGIC_1)
		return false;

	if (BINPRM_BUF_SIZE < PE_LFANEW_OFF + 4)
		return false;

	pe_off = get_unaligned_le32(bprm->buf + PE_LFANEW_OFF);
	if (pe_off < 0x40 || pe_off > PE_MAX_LFANEW)
		return false;

	if ((size_t)pe_off + 4 <= BINPRM_BUF_SIZE) {
		memcpy(sig, bprm->buf + pe_off, 4);
	} else {
		pos = pe_off;
		n = kernel_read(bprm->file, sig, sizeof(sig), &pos);
		if (n != sizeof(sig))
			return false;
	}

	return sig[0] == 'P' && sig[1] == 'E' && sig[2] == '\0' && sig[3] == '\0';
}

static int load_pe_binary(struct linux_binprm *bprm)
{
	struct file *file;
	int retval;

	/* Prevent recursion if already dispatched */
	if (bprm->have_execfd)
		return -ENOEXEC;

	if (!verify_pe_signature(bprm))
		return -ENOEXEC;

	would_dump(bprm, bprm->file);

	/* Drop original argv[0] and replace with [interp, bprm->interp, original argv[1..]] */
	retval = remove_arg_zero(bprm);
	if (retval)
		return retval;

	retval = copy_string_kernel(bprm->interp, bprm);
	if (retval < 0)
		return retval;
	bprm->argc++;

	retval = copy_string_kernel(interp, bprm);
	if (retval < 0)
		return retval;
	bprm->argc++;

	retval = bprm_change_interp(interp, bprm);
	if (retval < 0)
		return retval;

	file = open_exec(interp);
	if (IS_ERR(file))
		return PTR_ERR(file);

	bprm->interpreter = file;
	return 0;
}

static struct linux_binfmt pe_format = {
	.module      = THIS_MODULE,
	.load_binary = load_pe_binary,
};

static int __init init_pe_binfmt(void)
{
	insert_binfmt(&pe_format);
	pr_info("binfmt_pe: registered FavorOS PE (.exe) handler -> %s\n", interp);
	return 0;
}

static void __exit exit_pe_binfmt(void)
{
	unregister_binfmt(&pe_format);
	pr_info("binfmt_pe: unregistered FavorOS PE handler\n");
}

module_init(init_pe_binfmt);
module_exit(exit_pe_binfmt);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("FavorOS Project");
MODULE_DESCRIPTION("Native Linux binary format handler for Windows PE executables");
