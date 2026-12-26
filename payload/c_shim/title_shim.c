/*
 * ps5-titled: On-console PS5 native title & USB C shim.
 *
 * SPDX-License-Identifier: GPL-3.0-only
 */

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

#define PS5_TITLE_PATH_CAP 256
#define PS5_TITLE_NAME_CAP 128
#define PS5_TITLE_MAX_PAGE_LIMIT 32
#define PS5_TITLE_WINDOW_CAP (PS5_TITLE_MAX_PAGE_LIMIT + 1)

typedef struct {
    char path[PS5_TITLE_PATH_CAP];
    char name[PS5_TITLE_NAME_CAP];
    int32_t has_eboot;
    int32_t has_param;
    int32_t truncated;
} Ps5TitleEntry;

typedef struct {
    uint32_t count;
    int32_t has_more;
    uint32_t truncated_entries;
} Ps5TitlePageMeta;

/* Shared mount state codes (identical in ps5-sysprobe-mcp and ps5-title-mcp). */
#define PS5_MOUNT_UNMOUNTED      0
#define PS5_MOUNT_MOUNTED        1
#define PS5_MOUNT_CAPACITY_ERROR 2
#define PS5_MOUNT_STAT_ERROR     3

typedef struct {
    int32_t mounted;
    int32_t state;
    int32_t error_errno;
    uint64_t dev_id;
    uint64_t total_bytes;
    uint64_t free_bytes;
    uint32_t top_entries;
} Ps5UsbInfo;

typedef struct {
    char d_name[256];
    int32_t has_eboot;
    int32_t has_param;
} WindowCandidate;

static int ustrcmp(const char *a, const char *b) {
    const unsigned char *ua = (const unsigned char *)a;
    const unsigned char *ub = (const unsigned char *)b;
    while (*ua && *ua == *ub) {
        ua++;
        ub++;
    }
    return (int)*ua - (int)*ub;
}

static int file_exists(const char *p) {
    struct stat st;
    return stat(p, &st) == 0 && S_ISREG(st.st_mode);
}

static int copy_checked_str(char *dst, size_t cap, const char *src) {
    int n = snprintf(dst, cap, "%s", src);
    return (n < 0 || (size_t)n >= cap) ? 1 : 0;
}

static int format_checked_path(char *dst, size_t cap, const char *base, const char *name) {
    int n = snprintf(dst, cap, "%s/%s", base, name);
    return (n < 0 || (size_t)n >= cap) ? 1 : 0;
}

static void insert_sorted_candidate(
    WindowCandidate *win,
    uint32_t *wlen,
    uint32_t wcap,
    const char *d_name,
    int32_t has_eb,
    int32_t has_pa
) {
    uint32_t len = *wlen;
    uint32_t pos = len;
    while (pos > 0 && ustrcmp(d_name, win[pos - 1].d_name) < 0) {
        pos--;
    }
    if (pos >= wcap) {
        return;
    }
    uint32_t move_end = (len < wcap) ? len : (wcap - 1);
    for (uint32_t i = move_end; i > pos; i--) {
        win[i] = win[i - 1];
    }
    memset(&win[pos], 0, sizeof(win[pos]));
    snprintf(win[pos].d_name, sizeof(win[pos].d_name), "%s", d_name);
    win[pos].has_eboot = has_eb;
    win[pos].has_param = has_pa;
    if (len < wcap) {
        *wlen = len + 1;
    }
}

/*
 * Bounded-memory (O(limit), zero-heap) deterministic multi-root title scanner.
 *
 * Roots are scanned in the exact order provided in `roots[0..num_roots]`.
 * Within each root, entries are ordered strictly by unsigned UTF-8 byte order
 * of `d_name`, advancing past `offset` without loading all directory entries
 * into memory, and checking one lookahead entry (`limit + 1`) to set
 * `meta->has_more`. Detects C field truncation on both `path` and `name`.
 */
int32_t ps5_title_scan_page(
    const char *const *roots,
    uint32_t num_roots,
    uint32_t offset,
    uint32_t limit,
    Ps5TitleEntry *out,
    Ps5TitlePageMeta *meta
) {
    if (!meta) return -1;
    memset(meta, 0, sizeof(*meta));
    if (!roots || num_roots == 0 || !out || limit == 0 || limit > PS5_TITLE_MAX_PAGE_LIMIT) {
        return -1;
    }

    uint32_t remaining_skip = offset;
    uint32_t collected = 0;
    const uint32_t target = limit + 1;

    for (uint32_t r = 0; r < num_roots && collected < target; r++) {
        const char *base = roots[r];
        if (!base || !base[0]) continue;

        int has_lower = 0;
        char lower_name[256];
        lower_name[0] = '\0';

        while (collected < target) {
            WindowCandidate win[PS5_TITLE_WINDOW_CAP];
            uint32_t wlen = 0;

            DIR *d = opendir(base);
            if (!d) break;

            struct dirent *ent;
            while ((ent = readdir(d)) != NULL) {
                if (ent->d_name[0] == '.') continue;
                if (strlen(ent->d_name) >= sizeof(lower_name)) continue;
                if (has_lower && ustrcmp(ent->d_name, lower_name) <= 0) continue;
                if (wlen == PS5_TITLE_WINDOW_CAP &&
                    ustrcmp(ent->d_name, win[PS5_TITLE_WINDOW_CAP - 1].d_name) >= 0) {
                    continue;
                }

                char full[512];
                int fn = snprintf(full, sizeof(full), "%s/%s", base, ent->d_name);
                if (fn < 0 || (size_t)fn >= sizeof(full)) continue;

                struct stat st;
                if (stat(full, &st) != 0 || !S_ISDIR(st.st_mode)) continue;

                char p_eboot[560];
                char p_param[560];
                int has_eb = 0;
                int has_pa = 0;
                int en = snprintf(p_eboot, sizeof(p_eboot), "%s/eboot.bin", full);
                if (en > 0 && (size_t)en < sizeof(p_eboot)) {
                    has_eb = file_exists(p_eboot);
                }
                int pn = snprintf(p_param, sizeof(p_param), "%s/sce_sys/param.json", full);
                if (pn > 0 && (size_t)pn < sizeof(p_param)) {
                    has_pa = file_exists(p_param);
                }
                if (!has_eb && !has_pa && strncmp(ent->d_name, "PPSA", 4) != 0) {
                    continue;
                }

                insert_sorted_candidate(
                    win,
                    &wlen,
                    PS5_TITLE_WINDOW_CAP,
                    ent->d_name,
                    has_eb,
                    has_pa
                );
            }
            closedir(d);

            if (wlen == 0) break;

            snprintf(lower_name, sizeof(lower_name), "%s", win[wlen - 1].d_name);
            has_lower = 1;

            if (remaining_skip >= wlen) {
                remaining_skip -= wlen;
                if (wlen < PS5_TITLE_WINDOW_CAP) break;
                continue;
            }

            uint32_t start = remaining_skip;
            remaining_skip = 0;
            for (uint32_t i = start; i < wlen && collected < target; i++) {
                if (collected < limit) {
                    Ps5TitleEntry *dst = &out[collected];
                    memset(dst, 0, sizeof(*dst));
                    int path_trunc = format_checked_path(
                        dst->path, sizeof(dst->path), base, win[i].d_name
                    );
                    int name_trunc = copy_checked_str(
                        dst->name, sizeof(dst->name), win[i].d_name
                    );
                    dst->has_eboot = win[i].has_eboot;
                    dst->has_param = win[i].has_param;
                    dst->truncated = (path_trunc || name_trunc) ? 1 : 0;
                    if (dst->truncated) {
                        meta->truncated_entries++;
                    }
                }
                collected++;
            }

            if (wlen < PS5_TITLE_WINDOW_CAP) break;
        }
    }

    if (collected > limit) {
        meta->count = limit;
        meta->has_more = 1;
    } else {
        meta->count = collected;
        meta->has_more = 0;
    }
    return 0;
}

uint32_t ps5_title_scan_dir(const char *base, Ps5TitleEntry *out, uint32_t max_out) {
    if (!base || !out || max_out == 0) return 0;
    uint32_t lim = max_out > PS5_TITLE_MAX_PAGE_LIMIT ? PS5_TITLE_MAX_PAGE_LIMIT : max_out;
    Ps5TitlePageMeta meta;
    const char *roots[1] = { base };
    if (ps5_title_scan_page(roots, 1, 0, lim, out, &meta) != 0) {
        return 0;
    }
    return meta.count;
}

int64_t ps5_title_file_size(const char *path) {
    struct stat st;
    if (!path || stat(path, &st) != 0 || !S_ISREG(st.st_mode)) return -1;
    return (int64_t)st.st_size;
}

int32_t ps5_title_read_head(const char *path, uint8_t *buf, uint32_t max_len) {
    if (!path || !buf || max_len == 0) return -1;
    int fd = open(path, O_RDONLY);
    if (fd < 0) return -1;
    ssize_t n = read(fd, buf, max_len);
    close(fd);
    return n >= 0 ? (int32_t)n : -1;
}

int32_t ps5_title_open_ro(const char *path) {
    return path ? open(path, O_RDONLY) : -1;
}

int32_t ps5_title_read_fd(int32_t fd, uint8_t *buf, uint32_t len) {
    ssize_t n = read(fd, buf, len);
    return n >= 0 ? (int32_t)n : -1;
}

void ps5_title_close_fd(int32_t fd) {
    if (fd >= 0) close(fd);
}

void ps5_title_usb_stat_with_parent(
    const char *parent_dir,
    const char *mount_path,
    Ps5UsbInfo *out
) {
    memset(out, 0, sizeof(*out));
    if (!parent_dir || !parent_dir[0] || !mount_path || !mount_path[0]) {
        out->state = PS5_MOUNT_STAT_ERROR;
        out->error_errno = EINVAL;
        return;
    }

    struct stat parent_st;
    if (stat(parent_dir, &parent_st) != 0) {
        out->state = PS5_MOUNT_STAT_ERROR;
        out->error_errno = errno != 0 ? errno : EIO;
        return;
    }

    struct stat usb_st;
    if (stat(mount_path, &usb_st) != 0) {
        out->state = PS5_MOUNT_STAT_ERROR;
        out->error_errno = errno != 0 ? errno : EIO;
        return;
    }
    if (!S_ISDIR(usb_st.st_mode)) {
        out->state = PS5_MOUNT_STAT_ERROR;
        out->error_errno = ENOTDIR;
        return;
    }

    /* Same st_dev as /mnt means empty mountpoint directory, NOT a mounted USB volume. */
    if (usb_st.st_dev == parent_st.st_dev) {
        out->mounted = 0;
        out->state = PS5_MOUNT_UNMOUNTED;
        out->error_errno = 0;
        return;
    }

    out->mounted = 1;
    out->dev_id = (uint64_t)usb_st.st_dev;

    struct statvfs vfs;
    if (statvfs(mount_path, &vfs) != 0) {
        out->state = PS5_MOUNT_CAPACITY_ERROR;
        out->error_errno = errno != 0 ? errno : EIO;
    } else {
        uint64_t bsz = vfs.f_frsize > 0 ? (uint64_t)vfs.f_frsize : (uint64_t)vfs.f_bsize;
        if (bsz == 0) {
            out->state = PS5_MOUNT_CAPACITY_ERROR;
            out->error_errno = EIO;
        } else {
            out->state = PS5_MOUNT_MOUNTED;
            out->error_errno = 0;
            out->total_bytes = (uint64_t)vfs.f_blocks * bsz;
            out->free_bytes = (uint64_t)vfs.f_bavail * bsz;
        }
    }

    DIR *d = opendir(mount_path);
    if (d) {
        struct dirent *ent;
        while ((ent = readdir(d)) != NULL) {
            if (ent->d_name[0] != '.') out->top_entries++;
        }
        closedir(d);
    }
}

void ps5_title_usb_stat(const char *mount_path, Ps5UsbInfo *out) {
    ps5_title_usb_stat_with_parent("/mnt", mount_path, out);
}

static int verify_usb_device_unchanged(
    const char *parent_dir,
    const char *usb_root,
    uint64_t expected_dev
) {
    struct stat parent_st, usb_st;
    if (stat(parent_dir, &parent_st) != 0) return -1;
    if (stat(usb_root, &usb_st) != 0) return -1;
    if (!S_ISDIR(usb_st.st_mode)) return -1;
    if (usb_st.st_dev == parent_st.st_dev) return -1;
    if ((uint64_t)usb_st.st_dev != expected_dev) return -1;
    return 0;
}

static int copy_single_file_atomic(const char *src, const char *dst) {
    int in_fd = open(src, O_RDONLY);
    if (in_fd < 0) return -1;

    char tmp[320];
    int tn = snprintf(tmp, sizeof(tmp), "%s.tmp", dst);
    if (tn < 0 || (size_t)tn >= sizeof(tmp)) {
        close(in_fd);
        errno = ENAMETOOLONG;
        return -1;
    }

    int out_fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (out_fd < 0) {
        close(in_fd);
        return -1;
    }
    uint8_t buf[4096];
    ssize_t n;
    int rc = 0;
    while ((n = read(in_fd, buf, sizeof(buf))) > 0) {
        ssize_t off = 0;
        while (off < n) {
            ssize_t w = write(out_fd, buf + off, (size_t)(n - off));
            if (w <= 0) { rc = -1; break; }
            off += w;
        }
        if (rc < 0) break;
    }
    if (n < 0) rc = -1;
    if (rc == 0 && fsync(out_fd) != 0) rc = -1;
    close(out_fd);
    close(in_fd);
    if (rc == 0) {
        if (rename(tmp, dst) != 0) {
            unlink(tmp);
            return -1;
        }
    } else {
        unlink(tmp);
    }
    return rc;
}

static int extract_usb_root(const char *src_dir, char *out_root, size_t cap) {
    static const char *ROOTS[4] = {"/mnt/usb0", "/mnt/usb1", "/mnt/usb2", "/mnt/usb3"};
    if (!src_dir || cap < 10) return -1;
    for (int i = 0; i < 4; i++) {
        size_t len = strlen(ROOTS[i]);
        if (strncmp(src_dir, ROOTS[i], len) == 0 &&
            (src_dir[len] == '/' || src_dir[len] == '\0')) {
            snprintf(out_root, cap, "%s", ROOTS[i]);
            return 0;
        }
    }
    return -1;
}

int32_t ps5_title_copy_core_files_checked(
    const char *parent_dir,
    const char *usb_root,
    const char *src_dir,
    const char *dst_dir,
    int32_t dry_run,
    int32_t *out_errno
) {
    static const char *SUBS[4] = {
        "eboot.bin",
        "sce_sys/param.json",
        "sce_sys/icon0.png",
        "sce_module/libc.prx"
    };
    if (out_errno) *out_errno = 0;
    if (!parent_dir || !usb_root || !src_dir || !dst_dir) {
        if (out_errno) *out_errno = EINVAL;
        return -1;
    }

    /* Step 1: Pre-validate USB volume mount via st_dev before any copy/dry-run. */
    Ps5UsbInfo u;
    ps5_title_usb_stat_with_parent(parent_dir, usb_root, &u);
    if (!u.mounted) {
        if (out_errno) {
            *out_errno = (u.state == PS5_MOUNT_STAT_ERROR && u.error_errno != 0)
                             ? u.error_errno
                             : ENODEV;
        }
        return -1;
    }
    uint64_t expected_dev = u.dev_id;

    struct stat src_st;
    if (stat(src_dir, &src_st) != 0 || !S_ISDIR(src_st.st_mode)) {
        if (out_errno) *out_errno = errno != 0 ? errno : ENOENT;
        return -1;
    }
    if ((uint64_t)src_st.st_dev != expected_dev) {
        if (out_errno) *out_errno = ENODEV;
        return -1;
    }

    if (!dry_run) {
        char sub[280];
        mkdir("/data/homebrew", 0755);
        mkdir(dst_dir, 0755);
        int sn = snprintf(sub, sizeof(sub), "%s/sce_sys", dst_dir);
        if (sn < 0 || (size_t)sn >= sizeof(sub)) {
            if (out_errno) *out_errno = ENAMETOOLONG;
            return -1;
        }
        mkdir(sub, 0755);
        sn = snprintf(sub, sizeof(sub), "%s/sce_module", dst_dir);
        if (sn < 0 || (size_t)sn >= sizeof(sub)) {
            if (out_errno) *out_errno = ENAMETOOLONG;
            return -1;
        }
        mkdir(sub, 0755);
    }

    int32_t copied = 0;
    for (int i = 0; i < 4; i++) {
        if (verify_usb_device_unchanged(parent_dir, usb_root, expected_dev) != 0) {
            if (out_errno) *out_errno = ENODEV;
            return -1;
        }
        char sp[280], dp[280];
        int sn = snprintf(sp, sizeof(sp), "%s/%s", src_dir, SUBS[i]);
        int dn = snprintf(dp, sizeof(dp), "%s/%s", dst_dir, SUBS[i]);
        if (sn < 0 || (size_t)sn >= sizeof(sp) || dn < 0 || (size_t)dn >= sizeof(dp)) {
            if (out_errno) *out_errno = ENAMETOOLONG;
            return -1;
        }
        if (!file_exists(sp)) continue;
        if (!dry_run) {
            if (copy_single_file_atomic(sp, dp) != 0) {
                if (out_errno) *out_errno = errno != 0 ? errno : EIO;
                return -1;
            }
            /* Re-validate volume after each file copy to detect disconnect/swap mid-transfer. */
            if (verify_usb_device_unchanged(parent_dir, usb_root, expected_dev) != 0) {
                unlink(dp);
                if (out_errno) *out_errno = ENODEV;
                return -1;
            }
        }
        copied++;
    }

    if (copied == 0) {
        if (out_errno) *out_errno = ENOENT;
        return -1;
    }
    return copied;
}

int32_t ps5_title_copy_core_files(const char *src_dir, const char *dst_dir, int32_t dry_run) {
    char usb_root[16];
    if (extract_usb_root(src_dir, usb_root, sizeof(usb_root)) != 0) {
        return -1;
    }
    int32_t err = 0;
    return ps5_title_copy_core_files_checked("/mnt", usb_root, src_dir, dst_dir, dry_run, &err);
}
