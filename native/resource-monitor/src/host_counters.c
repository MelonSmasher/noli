// Host-wide counters for the status bar's machine load, read with syscalls and IOKit, never a process.
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/storage/IOBlockStorageDriver.h>
#include <mach/mach.h>
#include <net/if.h>
#include <net/if_dl.h>
#include <net/route.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <sys/sysctl.h>

static mach_port_t host_port(void) {
    // One send right for the process: mach_host_self() adds a reference on every call.
    static mach_port_t port = MACH_PORT_NULL;
    if (port == MACH_PORT_NULL) port = mach_host_self();
    return port;
}

int noli_host_cpu_ticks(uint64_t *busy, uint64_t *total) {
    host_cpu_load_info_data_t load;
    mach_msg_type_number_t count = HOST_CPU_LOAD_INFO_COUNT;
    if (host_statistics(host_port(), HOST_CPU_LOAD_INFO, (host_info_t)&load, &count) != KERN_SUCCESS)
        return -1;
    uint64_t used = (uint64_t)load.cpu_ticks[CPU_STATE_USER] + load.cpu_ticks[CPU_STATE_SYSTEM] +
                    load.cpu_ticks[CPU_STATE_NICE];
    *busy = used;
    *total = used + load.cpu_ticks[CPU_STATE_IDLE];
    return 0;
}

// Available matches the server's vm_stat formula (free + inactive + speculative): vm_stat prints
// free minus speculative, and the raw free_count already includes speculative pages.
int noli_host_memory(uint64_t *total, uint64_t *available) {
    uint64_t memsize = 0;
    size_t size = sizeof(memsize);
    if (sysctlbyname("hw.memsize", &memsize, &size, NULL, 0) != 0) return -1;
    vm_statistics64_data_t vm;
    mach_msg_type_number_t count = HOST_VM_INFO64_COUNT;
    if (host_statistics64(host_port(), HOST_VM_INFO64, (host_info64_t)&vm, &count) != KERN_SUCCESS)
        return -1;
    vm_size_t page = 0;
    if (host_page_size(host_port(), &page) != KERN_SUCCESS || page == 0) return -1;
    *total = memsize;
    *available = ((uint64_t)vm.free_count + vm.inactive_count) * page;
    return 0;
}

static int dictionary_u64(CFDictionaryRef dictionary, CFStringRef key, uint64_t *out) {
    CFTypeRef value = CFDictionaryGetValue(dictionary, key);
    if (!value || CFGetTypeID(value) != CFNumberGetTypeID()) return -1;
    int64_t number = 0;
    if (!CFNumberGetValue((CFNumberRef)value, kCFNumberSInt64Type, &number) || number < 0) return -1;
    *out = (uint64_t)number;
    return 0;
}

// Disk images (DMGs, simulator runtimes) sit on a virtual interconnect; their I/O is counted
// again on the physical disk that holds the image.
static int is_virtual(io_registry_entry_t driver) {
    io_registry_entry_t device = IO_OBJECT_NULL;
    if (IORegistryEntryGetParentEntry(driver, kIOServicePlane, &device) != KERN_SUCCESS) return 0;
    int on_virtual = 0;
    CFTypeRef protocol = IORegistryEntryCreateCFProperty(device, CFSTR("Protocol Characteristics"),
                                                         kCFAllocatorDefault, 0);
    if (protocol) {
        if (CFGetTypeID(protocol) == CFDictionaryGetTypeID()) {
            CFTypeRef interconnect =
                CFDictionaryGetValue((CFDictionaryRef)protocol, CFSTR("Physical Interconnect"));
            on_virtual = interconnect && CFGetTypeID(interconnect) == CFStringGetTypeID() &&
                      CFStringCompare((CFStringRef)interconnect, CFSTR("Virtual Interface"), 0) ==
                          kCFCompareEqualTo;
        }
        CFRelease(protocol);
    }
    IOObjectRelease(device);
    return on_virtual;
}

typedef void (*driver_visitor)(void *, uint32_t, uint64_t);

// Lists the physical disks' storage drivers, each once however many APFS volumes it holds: the
// drivers, not the mounts. The caller keeps each entry for later reads and releases it with
// noli_release_entry. MACH_PORT_NULL is the default main port on every macOS release
// (kIOMainPortDefault is 12+).
int noli_block_storage_drivers(void *context, driver_visitor visit) {
    io_iterator_t drivers = IO_OBJECT_NULL;
    if (IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching(kIOBlockStorageDriverClass),
                                     &drivers) != KERN_SUCCESS)
        return -1;
    io_registry_entry_t driver;
    while ((driver = IOIteratorNext(drivers)) != IO_OBJECT_NULL) {
        uint64_t id = 0;
        if (!is_virtual(driver) && IORegistryEntryGetRegistryEntryID(driver, &id) == KERN_SUCCESS) {
            visit(context, driver, id);
        } else {
            IOObjectRelease(driver);
        }
    }
    IOObjectRelease(drivers);
    return 0;
}

// One driver's cumulative bytes; fails once the disk has gone away.
int noli_block_storage_read(uint32_t driver, uint64_t *read, uint64_t *written) {
    CFTypeRef statistics = IORegistryEntryCreateCFProperty(
        driver, CFSTR(kIOBlockStorageDriverStatisticsKey), kCFAllocatorDefault, 0);
    if (!statistics) return -1;
    int status = -1;
    if (CFGetTypeID(statistics) == CFDictionaryGetTypeID() &&
        dictionary_u64((CFDictionaryRef)statistics,
                       CFSTR(kIOBlockStorageDriverStatisticsBytesReadKey), read) == 0 &&
        dictionary_u64((CFDictionaryRef)statistics,
                       CFSTR(kIOBlockStorageDriverStatisticsBytesWrittenKey), written) == 0)
        status = 0;
    CFRelease(statistics);
    return status;
}

void noli_release_entry(uint32_t entry) { IOObjectRelease(entry); }

typedef void (*interface_visitor)(void *, const char *, size_t, uint64_t, uint64_t);

// Every interface's 64-bit byte counters from one routing sysctl, as netstat -ib reads them;
// no address lookups.
int noli_network_stats(void *context, interface_visitor visit) {
    int mib[] = {CTL_NET, PF_ROUTE, 0, 0, NET_RT_IFLIST2, 0};
    size_t length = 0;
    if (sysctl(mib, 6, NULL, &length, NULL, 0) != 0) return -1;
    char *buffer = malloc(length);
    if (!buffer) return -1;
    if (sysctl(mib, 6, buffer, &length, NULL, 0) != 0) {
        free(buffer);
        return -1;
    }
    for (char *next = buffer; next + sizeof(struct if_msghdr) <= buffer + length;) {
        struct if_msghdr *header = (struct if_msghdr *)next;
        if (header->ifm_msglen == 0) break;
        if (header->ifm_type == RTM_IFINFO2 && header->ifm_msglen >= sizeof(struct if_msghdr2) +
                                                                      sizeof(struct sockaddr_dl)) {
            struct if_msghdr2 *info = (struct if_msghdr2 *)header;
            struct sockaddr_dl *link = (struct sockaddr_dl *)(info + 1);
            if (link->sdl_data + link->sdl_nlen <= next + header->ifm_msglen)
                visit(context, link->sdl_data, link->sdl_nlen, info->ifm_data.ifi_ibytes,
                      info->ifm_data.ifi_obytes);
        }
        next += header->ifm_msglen;
    }
    free(buffer);
    return 0;
}
