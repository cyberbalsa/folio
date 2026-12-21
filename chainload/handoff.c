// SPDX-License-Identifier: GPL-2.0-only
/* One fixed RAM destination, no kexec API, storage access, or boot hooks. */
#include <linux/module.h>
#include <linux/mm.h>
#include <linux/fs.h>
#include <linux/miscdevice.h>
#include <linux/mutex.h>
#include <linux/reboot.h>
#include <linux/utsname.h>
#include <linux/io.h>
#include <linux/capability.h>
#include <asm/uaccess.h>
#include <asm/cacheflush.h>

#define DEST 0x72000000UL
#define LIMIT (8UL * 1024 * 1024)
#define COMMIT 0x505701UL
#define CLEAR 0x505702UL
#define STATUS 0x505703UL
#define ROOM (PAGE_SIZE - 16)

struct node { u32 next, dest, bytes, unused; unsigned char data[ROOM]; };
static struct node *head, *held;
static void *control;
static unsigned long staged;
static DEFINE_MUTEX(gate);
static unsigned long symbol_lookup;
module_param(symbol_lookup, ulong, 0400);
/* Staging is the default. A deliberate module parameter permits commitment. */
static int allow_jump;
module_param(allow_jump, int, 0400);
static int lab_once;
module_param(lab_once, int, 0400);
static void (*restart_prepare)(char *);
static unsigned long idmap, finish;
static void __iomem *handoff_ccm, *handoff_mmc[2];
extern const char pw1_transition_start[], pw1_transition_end[];

/* Observe inherited bus masters after device_shutdown. Do not access an
 * eSDHC whose IPG and functional gates are not both enabled. Offsets and
 * gates follow the vendor mx_sdhci.h and clock_mx50_yoshime.c. */
static void audit_handoff(void)
{
    u32 gates = readl(handoff_ccm + 0x74);
    unsigned int i;
    printk(KERN_EMERG "PW1 CHAIN gates ccgr3=%08x ccgr4=%08x ccgr6=%08x ccgr7=%08x\n",
           gates, readl(handoff_ccm + 0x78), readl(handoff_ccm + 0x80),
           readl(handoff_ccm + 0x84));
    for (i = 0; i < 2; i++) {
        if (((gates >> (4 + i * 4)) & 15) != 15) continue;
        printk(KERN_EMERG "PW1 CHAIN esdhc%u present=%08x sysctl=%08x irq=%08x\n",
               i + 2, readl(handoff_mmc[i] + 0x24),
               readl(handoff_mmc[i] + 0x2c), readl(handoff_mmc[i] + 0x30));
    }
}

static void free_list(struct node *p)
{
    while (p) {
        struct node *next = p->next ? phys_to_virt(p->next) : NULL;
        free_page((unsigned long)p);
        p = next;
    }
}

static void clear_image(void)
{
    free_list(head); free_list(held);
    head = held = NULL;
    if (control) free_page((unsigned long)control);
    control = NULL;
    staged = 0;
}

/* Hold rejected pages until staging finishes, preventing repeated allocation
 * of the same destination page. Bound this extra memory to 8 MiB. */
static struct node *source_page(unsigned int *rejected)
{
    struct node *p;
    unsigned long address;
    for (;;) {
        p = (void *)get_zeroed_page(GFP_KERNEL | __GFP_NORETRY | __GFP_NOWARN);
        if (!p) return NULL;
        address = virt_to_phys(p);
        if (address >= 0x70000000UL && address < 0x7fffc000UL &&
            (address < DEST || address >= DEST + LIMIT)) return p;
        p->next = held ? virt_to_phys(held) : 0;
        held = p;
        if (++*rejected >= 2048) return NULL;
    }
}

static ssize_t stage(struct file *file, const char __user *buf,
                     size_t len, loff_t *offset)
{
    struct node *p, *tail = NULL;
    unsigned int rejected = 0;
    unsigned long pos;
    u32 header[12];
    int error = -ENOMEM;
    if (!capable(CAP_SYS_BOOT)) return -EPERM;
    if (len < sizeof(header) || len > LIMIT) return -EINVAL;
    if (copy_from_user(header, buf, sizeof(header))) return -EFAULT;
    if (header[9] != 0x016f2818 || header[11] <= header[10] ||
        header[11] - header[10] >= len) return -ENOEXEC;
    if (mutex_lock_interruptible(&gate)) return -ERESTARTSYS;
    if (head) { error = -EBUSY; goto out; }
    control = source_page(&rejected);
    if (!control) goto fail;
    for (pos = 0; pos < len; pos += p->bytes) {
        p = source_page(&rejected);
        if (!p) goto fail;
        if (tail) tail->next = virt_to_phys(p); else head = p;
        tail = p;
        p->dest = DEST + pos;
        p->bytes = min_t(unsigned long, ROOM, len - pos);
        if (copy_from_user(p->data, buf + pos, p->bytes)) {
            error = -EFAULT; goto fail;
        }
    }
    staged = len;
    printk(KERN_INFO "PW1 CHAIN staged=%lu rejected=%u entry=%08lx\n",
           staged, rejected, DEST);
    mutex_unlock(&gate);
    return len;
fail:
    clear_image();
out:
    mutex_unlock(&gate);
    return error;
}

static ssize_t readback(struct file *file, char __user *buf,
                        size_t len, loff_t *offset)
{
    struct node *p;
    unsigned long skip, copied = 0, amount;
    int rc;
    if (!capable(CAP_SYS_BOOT)) return -EPERM;
    if (*offset < 0) return -EINVAL;
    if (mutex_lock_interruptible(&gate)) return -ERESTARTSYS;
    skip = *offset;
    for (p = head; p && copied < len;
         p = p->next ? phys_to_virt(p->next) : NULL) {
        if (skip >= p->bytes) { skip -= p->bytes; continue; }
        amount = min_t(unsigned long, p->bytes - skip, len - copied);
        if (copy_to_user(buf + copied, p->data + skip, amount)) {
            rc = -EFAULT; goto out_read;
        }
        copied += amount; skip = 0;
    }
    *offset += copied;
    rc = copied;
out_read:
    mutex_unlock(&gate);
    return rc;
}

static long operation(struct file *file, unsigned int cmd, unsigned long arg)
{
    unsigned long *args;
    void (*transition)(unsigned long *);
    void __iomem *wdog, *src;
    u32 scr;
    u16 wcr;
    int rc = -EINVAL;
    if (!capable(CAP_SYS_BOOT)) return -EPERM;
    if (arg && cmd != STATUS) return -EINVAL;
    if (mutex_lock_interruptible(&gate)) return -ERESTARTSYS;
    if (cmd == CLEAR) { clear_image(); rc = 0; goto out; }
    if (cmd != STATUS && (cmd != COMMIT || !staged)) goto out;
    if (cmd == COMMIT && !allow_jump) { rc = -EPERM; goto out; }
    /* Read only: require an already armed timer and unmasked WDOG1 route.
     * These mappings do not change either controller's configuration. */
    wdog = ioremap(0x53f98000, 2);
    src = ioremap(0x53fd0000, 4);
    if (!wdog || !src) {
        if (wdog) iounmap(wdog);
        if (src) iounmap(src);
        rc = -ENOMEM; goto out;
    }
    wcr = readw(wdog); scr = readl(src);
    iounmap(wdog); iounmap(src);
    if (cmd == STATUS) {
        u32 state[3] = {wcr, scr, staged};
        rc = copy_to_user((void __user *)arg, state, sizeof(state)) ? -EFAULT : 0;
        goto out;
    }
    printk(KERN_INFO "PW1 CHAIN watchdog wcr=%04x src=%08x\n", wcr, scr);
    if (!(wcr & 4) || ((scr >> 7) & 15) != 10 || (wcr >> 8) < 41) {
        rc = -ENODEV; goto out;
    }
    memcpy(control, pw1_transition_start,
           pw1_transition_end - pw1_transition_start);
    args = control + 512;
    args[0] = idmap; args[1] = finish;
    args[2] = (unsigned long)cpu_cache.flush_kern_all;
    args[3] = virt_to_phys(control);
    args[4] = (unsigned long)control + PAGE_SIZE;
    args[5] = virt_to_phys(head); args[6] = DEST;
    flush_icache_range((unsigned long)control, (unsigned long)control + PAGE_SIZE);
    transition = control;
    printk(KERN_EMERG "PW1 CHAIN committing RAM-only handoff\n");
    restart_prepare(NULL);
    local_irq_disable(); local_fiq_disable();
    audit_handoff();
    transition(args);
    for (;;) cpu_relax();
out:
    mutex_unlock(&gate);
    return rc;
}

static const struct file_operations operations = {
    .owner = THIS_MODULE, .write = stage, .read = readback,
    .unlocked_ioctl = operation,
};
static struct miscdevice device = {
    .minor = MISC_DYNAMIC_MINOR, .name = "pw1-chain", .fops = &operations,
};

static int __init start(void)
{
    unsigned long (*lookup)(const char *) = (void *)symbol_lookup;
    void __iomem *lab;
    int permitted;
    if (strcmp(utsname()->release, "2.6.31-rt11-lab126") ||
        num_online_cpus() != 1 || !lookup ||
        symbol_lookup < PAGE_OFFSET || symbol_lookup >= PAGE_OFFSET + 0x10000000)
        return -ENODEV;
    BUILD_BUG_ON(sizeof(struct node) != PAGE_SIZE);
    if (pw1_transition_end - pw1_transition_start > 512) return -E2BIG;
    idmap = lookup("setup_mm_for_reboot");
    finish = lookup("cpu_v7_proc_fin");
    restart_prepare = (void *)lookup("kernel_restart_prepare");
    if (!idmap || !finish || !restart_prepare) return -ENOENT;
    if (lab_once) {
        lab = ioremap(0x41010000, 4096);
        if (!lab) return -ENOMEM;
        permitted = readl(lab + 0xff0) == 0x45593231 && readl(lab + 0xff4) == 1;
        iounmap(lab);
        if (!permitted) return -ENODEV;
    }
    handoff_ccm = ioremap(0x53fd4000, 4096);
    handoff_mmc[0] = ioremap(0x50008000, 4096);
    handoff_mmc[1] = ioremap(0x50020000, 4096);
    permitted = -ENOMEM;
    if (handoff_ccm && handoff_mmc[0] && handoff_mmc[1]) {
        printk(KERN_INFO "PW1 CHAIN ready jump=%d no kexec interface\n", allow_jump);
        permitted = misc_register(&device);
        if (!permitted) return 0;
    }
    if (handoff_mmc[1]) iounmap(handoff_mmc[1]);
    if (handoff_mmc[0]) iounmap(handoff_mmc[0]);
    if (handoff_ccm) iounmap(handoff_ccm);
    return permitted;
}
static void __exit stop(void)
{
    misc_deregister(&device);
    clear_image();
    iounmap(handoff_mmc[1]); iounmap(handoff_mmc[0]); iounmap(handoff_ccm);
}
module_init(start);
module_exit(stop);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("PW1 explicit volatile kernel handoff");
