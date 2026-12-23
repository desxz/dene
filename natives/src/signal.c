#include <signal.h>
#include <unistd.h>

static volatile sig_atomic_t dene_stop_flag = 0;
static volatile sig_atomic_t dene_exit_mode = 0;

static void dene_on_signal(int sig) {
    (void)sig;
    if (dene_exit_mode) {
        _exit(0);
    }
    dene_stop_flag = 1;
}

int dene_signal_install(void) {
    struct sigaction sa;
    sa.sa_handler = dene_on_signal;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = 0;
    sigaction(SIGINT, &sa, 0);
    sigaction(SIGTERM, &sa, 0);
    sigaction(SIGHUP, &sa, 0);
    return 0;
}

void dene_signal_mode(int mode) {
    dene_exit_mode = mode;
}

int dene_signal_pending(void) {
    return dene_stop_flag ? 1 : 0;
}

void dene_signal_clear(void) {
    dene_stop_flag = 0;
}
