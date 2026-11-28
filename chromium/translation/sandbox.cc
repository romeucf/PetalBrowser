#include "sandbox.h"

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#elif defined(__linux__)
#include <seccomp.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <unistd.h>
#endif

namespace petal::translation {

bool PrepareSandbox() {
#if defined(_WIN32)
  // The browser-owned broker must apply these constraints before resuming us.
  HANDLE token = nullptr;
  if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token))
    return false;
  DWORD is_container = 0;
  DWORD size = 0;
  const bool app_container =
      GetTokenInformation(token, TokenIsAppContainer, &is_container,
                          sizeof(is_container), &size) &&
      is_container != 0;
  TOKEN_GROUPS capabilities{};
  const bool no_capabilities =
      GetTokenInformation(token, TokenCapabilities, &capabilities,
                          sizeof(capabilities), &size) &&
      capabilities.GroupCount == 0;
  CloseHandle(token);
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION job{};
  const DWORD limits =
      JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  return app_container && no_capabilities &&
         QueryInformationJobObject(nullptr, JobObjectExtendedLimitInformation,
                                   &job, sizeof(job), nullptr) &&
         (job.BasicLimitInformation.LimitFlags & limits) == limits &&
         job.BasicLimitInformation.ActiveProcessLimit == 1;
#elif defined(__linux__)
  const auto parent = getppid();
  return parent > 1 && prctl(PR_SET_PDEATHSIG, SIGKILL, 0, 0, 0) == 0 &&
         getppid() == parent && prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0;
#endif
}

bool SealSandbox() {
#if defined(_WIN32)
  return true;
#elif defined(__linux__)
  // Inference is synchronous. Prevent opening new files, sockets, executable
  // memory, or child processes while allowing allocator and stdio operations.
  auto filter = seccomp_init(SCMP_ACT_KILL_PROCESS);
  if (!filter)
    return false;
  bool ok = true;
  constexpr const char* calls[] = {
      "read", "readv", "write", "writev", "close", "fstat", "newfstatat",
      "lseek", "brk", "munmap", "mremap", "madvise", "futex", "clock_gettime",
      "clock_getres", "gettimeofday", "getrandom", "rt_sigreturn",
      "rt_sigprocmask", "rt_sigaction", "sigaltstack", "sched_yield",
      "sched_getaffinity", "getcpu", "getpid", "gettid", "exit", "exit_group"};
  for (const auto* syscall : calls) {
    const int number = seccomp_syscall_resolve_name(syscall);
    if (number >= 0 && seccomp_rule_add(filter, SCMP_ACT_ALLOW, number, 0) != 0)
      ok = false;
  }
  const auto no_exec = SCMP_CMP(2, SCMP_CMP_MASKED_EQ, PROT_EXEC, 0);
  ok = ok &&
       seccomp_rule_add(filter, SCMP_ACT_ALLOW, SCMP_SYS(mmap), 1, no_exec) == 0 &&
       seccomp_rule_add(filter, SCMP_ACT_ALLOW, SCMP_SYS(mprotect), 1, no_exec) == 0 &&
       seccomp_attr_set(filter, SCMP_FLTATR_CTL_TSYNC, 1) == 0 &&
       seccomp_load(filter) == 0;
  seccomp_release(filter);
  return ok;
#endif
}

}  // namespace petal::translation
