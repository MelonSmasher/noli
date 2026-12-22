#include <errno.h>
#include <libproc.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/proc_info.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <unistd.h>

// Includes compressed memory and excludes clean shared pages, unlike resident size.
uint64_t noli_physical_footprint(int pid) {
    struct rusage_info_v2 usage;
    if (proc_pid_rusage(pid, RUSAGE_INFO_V2, (rusage_info_t *)&usage) != 0) return 0;
    return usage.ri_phys_footprint;
}

typedef void (*identity_visitor)(void *, int, int, int, int64_t, const char *);

// Read all four identity fields from the same Darwin kernel snapshot.
int noli_process_identities(void *context, identity_visitor visit) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    for (int attempt = 0; attempt < 3; attempt++) {
        size_t len = 0;
        if (sysctl(mib, 3, NULL, &len, NULL, 0) != 0) return -1;
        len += 32 * sizeof(struct kinfo_proc); // Allow for forks between the two calls.
        struct kinfo_proc *rows = malloc(len);
        if (!rows) return -1;
        if (sysctl(mib, 3, rows, &len, NULL, 0) == 0) {
            for (size_t i = 0; i < len / sizeof(*rows); i++) {
                struct kinfo_proc *row = &rows[i];
                if (row->kp_proc.p_pid <= 0) continue;
                row->kp_proc.p_comm[sizeof(row->kp_proc.p_comm) - 1] = '\0';
                const struct timeval start = row->kp_proc.p_starttime;
                visit(context, row->kp_proc.p_pid, row->kp_eproc.e_ppid, row->kp_eproc.e_pgid,
                      (int64_t)start.tv_sec * 1000000 + start.tv_usec, row->kp_proc.p_comm);
            }
            free(rows);
            return 0;
        }
        int error = errno;
        free(rows);
        if (error != ENOMEM) break;
    }
    return -1;
}

static int read_identity(pid_t pid, struct proc_bsdinfo *info) {
    return proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, info, sizeof(*info)) == (int)sizeof(*info);
}

// Visits this user's processes whose descriptor `fd` is the regular file `dev`/`ino`. A process
// is reported only if its identity is unchanged across the descriptor read.
int noli_fd_marker_processes(void *context, identity_visitor visit, int fd, uint64_t dev,
                             uint64_t ino) {
    int capacity = proc_listallpids(NULL, 0);
    if (capacity <= 0) return -1;
    capacity += 256; // Allow for forks between the two calls.
    pid_t *pids = calloc((size_t)capacity, sizeof(*pids));
    if (!pids) return -1;
    int count = proc_listallpids(pids, capacity * (int)sizeof(*pids));
    if (count < 0) {
        free(pids);
        return -1;
    }
    uid_t uid = getuid();
    pid_t self = getpid();
    for (int i = 0; i < count; i++) {
        pid_t pid = pids[i];
        struct proc_bsdinfo before, after;
        if (pid <= 0 || pid == self || !read_identity(pid, &before) || before.pbi_uid != uid)
            continue;
        struct vnode_fdinfo file;
        if (proc_pidfdinfo(pid, fd, PROC_PIDFDVNODEINFO, &file, sizeof(file)) != (int)sizeof(file))
            continue;
        const struct vinfo_stat *stat = &file.pvi.vi_stat;
        // dev_t is 32 bits; a caller may hand a negative one over sign-extended.
        if (!S_ISREG(stat->vst_mode) || (uint32_t)stat->vst_dev != (uint32_t)dev ||
            (uint64_t)stat->vst_ino != ino)
            continue;
        if (!read_identity(pid, &after) || after.pbi_start_tvsec != before.pbi_start_tvsec ||
            after.pbi_start_tvusec != before.pbi_start_tvusec)
            continue;
        after.pbi_comm[sizeof(after.pbi_comm) - 1] = '\0';
        visit(context, pid, (int)after.pbi_ppid, (int)after.pbi_pgid,
              (int64_t)after.pbi_start_tvsec * 1000000 + (int64_t)after.pbi_start_tvusec,
              after.pbi_comm);
    }
    free(pids);
    return 0;
}
