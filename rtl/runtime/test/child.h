// Runs part of a test in a child process, for a check that must stop the run.
#pragma once

#include <sys/wait.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif

#include <csignal>
#include <cstdlib>
#include <string>

// How a child process ended, and what it wrote to standard error.
struct Child {
  int status = 0;
  std::string errors;

  // Whether it stopped with a message containing `error` or, given none, finished normally.
  bool ended(const char* error) const {
    if (!error) return WIFEXITED(status) && WEXITSTATUS(status) == 0;
    return WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT && errors.find(error) != std::string::npos;
  }
};

// Runs `body` in a child process.
template <class F>
Child run_child(F body) {
  int err[2];
  if (pipe(err) != 0) std::abort();
  const pid_t pid = fork();
  if (pid == 0) {
#ifdef __linux__
    prctl(PR_SET_DUMPABLE, 0);  // abort without a core dump, which a crash reporter such as apport takes a second over
#endif
    dup2(err[1], 2);
    body();
    std::_Exit(0);
  }
  close(err[1]);
  Child child;
  char buffer[4096];
  for (ssize_t n; (n = read(err[0], buffer, sizeof buffer)) > 0;)
    child.errors.append(buffer, static_cast<std::size_t>(n));
  close(err[0]);
  waitpid(pid, &child.status, 0);
  return child;
}
