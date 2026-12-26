/*
 * Host unit test exercising the PRODUCTION C scanner (`payload/c_shim/title_shim.c`)
 * on real temporary directories with 0, 1, 12, 13, 16, 24, 25, and 40 titles
 * (single root & multi-root), UTF-8 ("Ação 🎮"), quotes, backslashes, long names,
 * and C field truncation detection.
 */
#define _POSIX_C_SOURCE 200809L

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define PS5_TITLE_PATH_CAP 256
#define PS5_TITLE_NAME_CAP 128
#define PS5_TITLE_MAX_PAGE_LIMIT 32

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

int32_t ps5_title_scan_page(
    const char *const *roots,
    uint32_t num_roots,
    uint32_t offset,
    uint32_t limit,
    Ps5TitleEntry *out,
    Ps5TitlePageMeta *meta
);

static void create_title(const char *root, const char *name, int make_eboot) {
    char dir[512];
    int n = snprintf(dir, sizeof(dir), "%s/%s", root, name);
    assert(n > 0 && (size_t)n < sizeof(dir));
    assert(mkdir(dir, 0755) == 0);
    if (make_eboot) {
        char eb[560];
        snprintf(eb, sizeof(eb), "%s/eboot.bin", dir);
        int fd = open(eb, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        assert(fd >= 0);
        close(fd);
    }
}

static void rm_rf(const char *path) {
    char cmd[600];
    snprintf(cmd, sizeof(cmd), "rm -rf '%s'", path);
    int rc = system(cmd);
    (void)rc;
}

static void verify_count_pagination(const char *const *roots, uint32_t num_roots, uint32_t expected_total, uint32_t limit) {
    Ps5TitleEntry seen[128];
    uint32_t seen_len = 0;
    uint32_t offset = 0;
    uint32_t pages = 0;

    for (;;) {
        Ps5TitleEntry page[PS5_TITLE_MAX_PAGE_LIMIT];
        Ps5TitlePageMeta meta;
        assert(ps5_title_scan_page(roots, num_roots, offset, limit, page, &meta) == 0);
        assert(meta.count <= limit);
        pages++;
        assert(pages <= 20);

        for (uint32_t i = 0; i < meta.count; i++) {
            /* No duplicates across pages */
            for (uint32_t j = 0; j < seen_len; j++) {
                assert(strcmp(seen[j].path, page[i].path) != 0);
            }
            assert(seen_len < 128);
            seen[seen_len++] = page[i];
        }

        if (!meta.has_more) {
            break;
        }
        assert(meta.count == limit);
        offset += meta.count;
    }

    assert(seen_len == expected_total);

    /* Offset past end must return empty page with has_more=0 */
    Ps5TitleEntry empty_page[PS5_TITLE_MAX_PAGE_LIMIT];
    Ps5TitlePageMeta empty_meta;
    assert(ps5_title_scan_page(roots, num_roots, expected_total + 5, limit, empty_page, &empty_meta) == 0);
    assert(empty_meta.count == 0);
    assert(empty_meta.has_more == 0);
}

static void test_single_root_counts(void) {
    const uint32_t counts[] = {0, 1, 12, 13, 16, 24, 25, 40};
    for (size_t c = 0; c < sizeof(counts) / sizeof(counts[0]); c++) {
        uint32_t total = counts[c];
        char tmp[] = "/tmp/ps5_title_single_XXXXXX";
        assert(mkdtemp(tmp) != NULL);

        for (uint32_t i = 0; i < total; i++) {
            char name[64];
            snprintf(name, sizeof(name), "PPSA%05u", i);
            create_title(tmp, name, 1);
        }
        /* Non-title noise directory must be ignored */
        create_title(tmp, "not_a_title_dir", 0);

        const char *roots[1] = {tmp};
        verify_count_pagination(roots, 1, total, 12);

        if (total == 40) {
            /* Verify exact 12 + 12 + 12 + 4 page sizes */
            const uint32_t expected_sizes[4] = {12, 12, 12, 4};
            const int32_t expected_more[4] = {1, 1, 1, 0};
            uint32_t off = 0;
            for (int p = 0; p < 4; p++) {
                Ps5TitleEntry page[12];
                Ps5TitlePageMeta meta;
                assert(ps5_title_scan_page(roots, 1, off, 12, page, &meta) == 0);
                assert(meta.count == expected_sizes[p]);
                assert(meta.has_more == expected_more[p]);
                off += meta.count;
            }
        }
        rm_rf(tmp);
    }
}

static void test_multi_root_utf8_special_and_truncation(void) {
    char root_a[] = "/tmp/ps5_title_ra_XXXXXX";
    char root_b[] = "/tmp/ps5_title_rb_XXXXXX";
    assert(mkdtemp(root_a) != NULL);
    assert(mkdtemp(root_b) != NULL);

    /* 20 titles in root A including UTF-8, quotes, backslashes, and long name */
    create_title(root_a, "PPSA00001_Ação 🎮", 1);
    create_title(root_a, "PPSA00002_\"quoted\"_title", 1);
    create_title(root_a, "PPSA00003_back\\slash_title", 1);
    char long_ok[96];
    snprintf(long_ok, sizeof(long_ok), "PPSA00004_%s", "abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij");
    create_title(root_a, long_ok, 1);
    for (uint32_t i = 5; i <= 20; i++) {
        char name[64];
        snprintf(name, sizeof(name), "PPSA%05u", i);
        create_title(root_a, name, 1);
    }

    /* 20 titles in root B */
    for (uint32_t i = 21; i <= 40; i++) {
        char name[64];
        snprintf(name, sizeof(name), "PPSA%05u", i);
        create_title(root_b, name, 1);
    }

    const char *roots[2] = {root_a, root_b};
    verify_count_pagination(roots, 2, 40, 12);

    /* Verify truncation detection for >127-byte directory name */
    char root_t[] = "/tmp/ps5_title_tr_XXXXXX";
    assert(mkdtemp(root_t) != NULL);
    char huge[160];
    memset(huge, 'z', 140);
    memcpy(huge, "PPSA99999_", 10);
    huge[140] = '\0';
    create_title(root_t, huge, 1);

    const char *troots[1] = {root_t};
    Ps5TitleEntry page[4];
    Ps5TitlePageMeta meta;
    assert(ps5_title_scan_page(troots, 1, 0, 4, page, &meta) == 0);
    assert(meta.count == 1);
    assert(meta.has_more == 0);
    assert(page[0].truncated == 1);
    assert(meta.truncated_entries == 1);

    /* Verify invalid args rejected */
    assert(ps5_title_scan_page(troots, 1, 0, 0, page, &meta) == -1);
    assert(ps5_title_scan_page(troots, 1, 0, 33, page, &meta) == -1);

    rm_rf(root_a);
    rm_rf(root_b);
    rm_rf(root_t);
}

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

void ps5_title_usb_stat_with_parent(
    const char *parent_dir,
    const char *mount_path,
    Ps5UsbInfo *out
);

int32_t ps5_title_copy_core_files_checked(
    const char *parent_dir,
    const char *usb_root,
    const char *src_dir,
    const char *dst_dir,
    int32_t dry_run,
    int32_t *out_errno
);

static void test_usb_mount_detection_and_staging_guard(void) {
    char mnt_parent[] = "/tmp/ps5_mnt_XXXXXX";
    assert(mkdtemp(mnt_parent) != NULL);

    /* 1. Empty usb0 directory on the SAME filesystem as parent -> UNMOUNTED (not ghost 2 MiB!) */
    char usb0[256];
    snprintf(usb0, sizeof(usb0), "%s/usb0", mnt_parent);
    assert(mkdir(usb0, 0755) == 0);

    Ps5UsbInfo info;
    ps5_title_usb_stat_with_parent(mnt_parent, usb0, &info);
    assert(info.mounted == 0);
    assert(info.state == PS5_MOUNT_UNMOUNTED);
    assert(info.error_errno == 0);
    assert(info.total_bytes == 0);

    /* Staging from unmounted directory MUST fail with ENODEV */
    char fake_title[300];
    snprintf(fake_title, sizeof(fake_title), "%s/PPSA99516", usb0);
    create_title(usb0, "PPSA99516", 1);
    int32_t err = 0;
    assert(ps5_title_copy_core_files_checked(mnt_parent, usb0, fake_title, "/tmp/ps5_stage_out", 1, &err) == -1);
    assert(err == ENODEV);

    /* 2. Missing path -> STAT_ERROR with errno != 0 */
    char missing[256];
    snprintf(missing, sizeof(missing), "%s/usb_missing", mnt_parent);
    ps5_title_usb_stat_with_parent(mnt_parent, missing, &info);
    assert(info.mounted == 0);
    assert(info.state == PS5_MOUNT_STAT_ERROR);
    assert(info.error_errno == ENOENT);

    /* 3. Distinct filesystem device (e.g. /proc vs /tmp in Linux container) -> MOUNTED */
    struct stat st_parent, st_proc;
    if (stat(mnt_parent, &st_parent) == 0 && stat("/proc", &st_proc) == 0 &&
        st_parent.st_dev != st_proc.st_dev) {
        ps5_title_usb_stat_with_parent(mnt_parent, "/proc", &info);
        assert(info.mounted == 1);
        assert(info.state == PS5_MOUNT_MOUNTED || info.state == PS5_MOUNT_CAPACITY_ERROR);
        assert(info.dev_id == (uint64_t)st_proc.st_dev);
    }

    rm_rf(mnt_parent);
}

int main(void) {
    test_single_root_counts();
    test_multi_root_utf8_special_and_truncation();
    test_usb_mount_detection_and_staging_guard();
    printf("test_title_scanner: ALL PASSED (pagination + UTF-8 + truncation + 5A USB st_dev mount/staging guards)\n");
    return 0;
}
