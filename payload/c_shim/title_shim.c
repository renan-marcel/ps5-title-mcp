/*
 * ps5-titled: On-console PS5 native title & USB C shim.
 *
 * SPDX-License-Identifier: GPL-3.0-only
 */

#include <dirent.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>

typedef struct {
    char path[240];
    char name[64];
    int32_t has_eboot;
    int32_t has_param;
} Ps5TitleEntry;

typedef struct {
    int32_t mounted;
    uint64_t total_bytes;
    uint64_t free_bytes;
    uint32_t top_entries;
} Ps5UsbInfo;

static int file_exists(const char *p) {
    struct stat st;
    return stat(p, &st) == 0 && S_ISREG(st.st_mode);
}

uint32_t ps5_title_scan_dir(const char *base, Ps5TitleEntry *out, uint32_t max_out) {
    if (!base || !out || max_out == 0) return 0;
    DIR *d = opendir(base);
    if (!d) return 0;
    uint32_t count = 0;
    struct dirent *ent;
    while ((ent = readdir(d)) != NULL && count < max_out) {
        if (ent->d_name[0] == '.') continue;
        char full[240];
        snprintf(full, sizeof(full), "%s/%s", base, ent->d_name);
        struct stat st;
        if (stat(full, &st) != 0 || !S_ISDIR(st.st_mode)) continue;

        char p_eboot[280], p_param[280];
        snprintf(p_eboot, sizeof(p_eboot), "%s/eboot.bin", full);
        snprintf(p_param, sizeof(p_param), "%s/sce_sys/param.json", full);
        int has_eb = file_exists(p_eboot);
        int has_pa = file_exists(p_param);
        if (!has_eb && !has_pa && strncmp(ent->d_name, "PPSA", 4) != 0) {
            continue;
        }
        Ps5TitleEntry *dst = &out[count++];
        memset(dst, 0, sizeof(*dst));
        snprintf(dst->path, sizeof(dst->path), "%s", full);
        snprintf(dst->name, sizeof(dst->name), "%s", ent->d_name);
        dst->has_eboot = has_eb;
        dst->has_param = has_pa;
    }
    closedir(d);
    return count;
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

void ps5_title_usb_stat(const char *mount_path, Ps5UsbInfo *out) {
    memset(out, 0, sizeof(*out));
    if (!mount_path) return;
    struct statvfs st;
    if (statvfs(mount_path, &st) != 0 || st.f_blocks == 0) return;
    uint64_t bsz = st.f_frsize > 0 ? (uint64_t)st.f_frsize : (uint64_t)st.f_bsize;
    out->mounted = 1;
    out->total_bytes = (uint64_t)st.f_blocks * bsz;
    out->free_bytes = (uint64_t)st.f_bavail * bsz;
    DIR *d = opendir(mount_path);
    if (d) {
        struct dirent *ent;
        while ((ent = readdir(d)) != NULL) {
            if (ent->d_name[0] != '.') out->top_entries++;
        }
        closedir(d);
    }
}

static int copy_single_file(const char *src, const char *dst) {
    int in_fd = open(src, O_RDONLY);
    if (in_fd < 0) return -1;
    int out_fd = open(dst, O_WRONLY | O_CREAT | O_TRUNC, 0644);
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
    fsync(out_fd);
    close(out_fd);
    close(in_fd);
    return rc;
}

int32_t ps5_title_copy_core_files(const char *src_dir, const char *dst_dir, int32_t dry_run) {
    static const char *SUBS[4] = {
        "eboot.bin",
        "sce_sys/param.json",
        "sce_sys/icon0.png",
        "sce_module/libc.prx"
    };
    if (!src_dir || !dst_dir) return -1;
    if (!dry_run) {
        char sub[280];
        mkdir("/data/homebrew", 0755);
        mkdir(dst_dir, 0755);
        snprintf(sub, sizeof(sub), "%s/sce_sys", dst_dir);
        mkdir(sub, 0755);
        snprintf(sub, sizeof(sub), "%s/sce_module", dst_dir);
        mkdir(sub, 0755);
    }
    int32_t copied = 0;
    for (int i = 0; i < 4; i++) {
        char sp[280], dp[280];
        snprintf(sp, sizeof(sp), "%s/%s", src_dir, SUBS[i]);
        snprintf(dp, sizeof(dp), "%s/%s", dst_dir, SUBS[i]);
        if (!file_exists(sp)) continue;
        if (!dry_run) {
            if (copy_single_file(sp, dp) != 0) return -1;
        }
        copied++;
    }
    return copied;
}
