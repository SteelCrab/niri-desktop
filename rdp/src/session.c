/* Starting and stopping the desktop, the laptop's own screen, lock and key ring. */
#include "niri-rdp.h"
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#include <systemd/sd-bus.h>
#include <systemd/sd-login.h>

const char *desktop_unit = "niri-desktop.service";
unsigned desktop_vt = 8;

int run(int seconds, char *out, size_t outlen, const char *const *argv)
{
	int p[2] = { -1, -1 };
	if (out) { *out = 0; if (pipe2(p, O_CLOEXEC)) return -1; }
	pid_t pid = fork();
	if (pid < 0) { if (out) { close(p[0]); close(p[1]); } return -1; }
	if (!pid) {
		setpgid(0, 0);
		sigset_t none; sigemptyset(&none); sigprocmask(SIG_SETMASK, &none, NULL);
		int null = open("/dev/null", O_RDWR);
		dup2(null, 0); dup2(out ? p[1] : null, 1); dup2(null, 2);
		execvp(argv[0], (char *const *)argv);
		_exit(127);
	}
	uint32_t end = ms() + seconds * 1000;
	size_t n = 0;
	int status = -1, done = 0;
	if (out) close(p[1]);
	while (!done) {
		int left = (int)(end - ms());
		if (left <= 0) { kill(-pid, SIGKILL); waitpid(pid, NULL, 0); LOG("%s took too long", argv[0]); status = -1; break; }
		if (out && p[0] >= 0) {
			struct pollfd f = { p[0], POLLIN, 0 };
			if (poll(&f, 1, left < 50 ? left : 50) > 0) {
				char junk[256];
				ssize_t r = n + 1 < outlen ? read(p[0], out + n, outlen - 1 - n) : read(p[0], junk, sizeof junk);
				if (r > 0) { if (n + 1 < outlen) n += r; continue; }
				close(p[0]); p[0] = -1;
			}
		} else usleep(5000);
		int st;
		if ((out == NULL || p[0] < 0) && waitpid(pid, &st, WNOHANG) == pid) { done = 1; status = WIFEXITED(st) ? WEXITSTATUS(st) : -1; }
	}
	if (p[0] >= 0) close(p[0]);
	if (out) out[n] = 0;
	return status;
}

/* ---- logind and systemd --------------------------------------------------- */
#define LOGIN "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager"

static sd_bus *bus(void) { sd_bus *b = NULL; int e = sd_bus_open_system(&b); if (e < 0) LOG("no system bus: %s", strerror(-e)); return e < 0 ? NULL : b; }

/* id of our own login session on the laptop's screen, or NULL. free() it */
static char *our_session(void)
{
	char **all = NULL, *found = NULL;
	int n = sd_uid_get_sessions(getuid(), 0, &all);
	for (int i = 0; i < n; i++) {
		unsigned vt = 0;
		if (!found && sd_session_get_vt(all[i], &vt) >= 0 && vt == desktop_vt) found = all[i];
		else free(all[i]);
	}
	free(all);
	return found;
}

/* GNOME logins of this user. The VNC desktop that starts with the computer does not disturb niri. */
int other_desktops(int terminate)
{
	char **all = NULL;
	int count = 0, n = sd_uid_get_sessions(getuid(), 0, &all);
	sd_bus *b = terminate ? bus() : NULL;
	for (int i = 0; i < n; i++) {
		char *type = NULL, *class = NULL, *state = NULL, *service = NULL;
		unsigned vt = 0;
		sd_session_get_type(all[i], &type); sd_session_get_class(all[i], &class); sd_session_get_state(all[i], &state); sd_session_get_vt(all[i], &vt); sd_session_get_service(all[i], &service);
		if (type && class && service && !strncmp(service, "gdm", 3) && (!strcmp(type, "wayland") || !strcmp(type, "x11")) && !strncmp(class, "user", 4) && vt != desktop_vt) {
			count++;
			if (b && state && strcmp(state, "closing")) {
				sd_bus_error e = SD_BUS_ERROR_NULL;
				int r = sd_bus_call_method(b, LOGIN, "TerminateSession", &e, NULL, "s", all[i]);
				LOG("ending the other desktop, session %s: %s", all[i], r < 0 ? e.message : "ok");
				sd_bus_error_free(&e);
			}
		}
		free(type); free(class); free(state); free(service); free(all[i]);
	}
	free(all);
	sd_bus_flush_close_unref(b);
	return count;
}

int start_desktop(void)
{
	sd_bus *b = bus();
	if (!b) return -1;
	sd_bus_error e = SD_BUS_ERROR_NULL;
	int r = sd_bus_call_method(b, "org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "StartUnit", &e, NULL, "ss", desktop_unit, "replace");
	if (r < 0) LOG("cannot start %s: %s", desktop_unit, e.message ? e.message : strerror(-r));
	sd_bus_error_free(&e);
	sd_bus_flush_close_unref(b);
	return r < 0 ? -1 : 0;
}

int desktop_unit_alive(void)
{
	char state[64];
	RUN_OUT(5, state, "systemctl", "show", "-p", "ActiveState", "--value", desktop_unit);
	return !strncmp(state, "active", 6) || !strncmp(state, "activating", 10) || !strncmp(state, "deactivating", 12);
}

int current_vt(void)
{
	char b[32] = "";
	int fd = open("/sys/class/tty/tty0/active", O_RDONLY | O_CLOEXEC);
	if (fd < 0) return 0;
	ssize_t n = read(fd, b, sizeof b - 1);
	close(fd);
	return n > 3 && !strncmp(b, "tty", 3) ? atoi(b + 3) : 0;
}

int switch_vt(unsigned vt)
{
	sd_bus *b = bus();
	if (!b) return -1;
	sd_bus_error e = SD_BUS_ERROR_NULL;
	int r = sd_bus_call_method(b, "org.freedesktop.login1", "/org/freedesktop/login1/seat/seat0", "org.freedesktop.login1.Seat", "SwitchTo", &e, NULL, "u", vt);
	if (r < 0) LOG("cannot switch to screen %u: %s", vt, e.message ? e.message : strerror(-r));
	sd_bus_error_free(&e);
	sd_bus_flush_close_unref(b);
	for (int i = 0; r >= 0 && i < 40 && current_vt() != (int)vt; i++) usleep(50000);
	return current_vt() == (int)vt ? 0 : -1;
}

int vt_in_use(unsigned vt)
{
	char **all = NULL;
	int found = 0, n = sd_get_sessions(&all);
	for (int i = 0; i < n; i++) {
		unsigned v = 0;
		if (sd_session_get_vt(all[i], &v) >= 0 && v == vt) found = 1;
		free(all[i]);
	}
	free(all);
	return found;
}

/* Is a real person's login in front, and not just the login screen? */
int vt_taken_by_person(int only_others)
{
	char *id = NULL, *class = NULL;
	int person = 0;
	if (sd_seat_get_active("seat0", &id, NULL) >= 0 && id) {
		unsigned vt = 0;
		uid_t who = 0;
		sd_session_get_vt(id, &vt); sd_session_get_uid(id, &who);
		if (vt != desktop_vt && !(only_others && who == getuid()) && sd_session_get_class(id, &class) >= 0 && class) person = !strncmp(class, "user", 4);
	}
	free(id); free(class);
	return person;
}

int lid_closed(void)
{
	int closed = -1;
	sd_bus *b = bus();
	if (b && sd_bus_get_property_trivial(b, LOGIN, "LidClosed", NULL, 'b', &closed) < 0) closed = -1;
	sd_bus_flush_close_unref(b);
	return closed;
}

static int number_in(const char *path)
{
	char t[32] = "";
	int fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0) return -1;
	ssize_t n = read(fd, t, sizeof t - 1);
	close(fd);
	return n > 0 ? atoi(t) : -1;
}
int panel_dark(void) { return number_in("/sys/class/backlight/intel_backlight/brightness") == 0; }
/* The laptop's own panel is dark while somebody is connected, and gets its light back afterwards. */
void panel_light(Sub *s, int off)
{
	int now = number_in("/sys/class/backlight/intel_backlight/brightness"), value;
	if (now < 0) return;
	if (off && now > 0) s->old_light = now;
	else if (now == 0 && s->old_light <= 0) s->old_light = number_in("/run/niri-desktop.light"); /* we were restarted; see niri-desktop-screen */
	if (off) value = 0;
	else if (s->old_light > 0) value = s->old_light;
	else return;
	char *id = our_session();
	sd_bus *b = bus();
	if (b && id) {
		sd_bus_message *m = NULL;
		sd_bus_error e = SD_BUS_ERROR_NULL;
		const char *path = NULL;
		int r = -1;
		if (sd_bus_call_method(b, LOGIN, "GetSession", NULL, &m, "s", id) >= 0 && sd_bus_message_read(m, "o", &path) >= 0)
			r = sd_bus_call_method(b, "org.freedesktop.login1", path, "org.freedesktop.login1.Session", "SetBrightness", &e, NULL, "ssu", "backlight", "intel_backlight", (uint32_t)value);
		if (r < 0) LOG("cannot change the light of the screen: %s", e.message ? e.message : "?");
		else if (!off) s->old_light = 0;
		sd_bus_error_free(&e);
		sd_bus_message_unref(m);
	}
	free(id);
	sd_bus_flush_close_unref(b);
}

/* ---- lock ---------------------------------------------------------------- */
/* How many swaylock processes this user has; sends them a signal when "sig" is not 0. */
static int swaylocks(int sig)
{
	DIR *d = opendir("/proc");
	int count = 0;
	for (struct dirent *e; d && (e = readdir(d));) {
		char path[64], name[32] = "";
		struct stat st;
		int pid = atoi(e->d_name);
		if (pid <= 0) continue;
		snprintf(path, sizeof path, "/proc/%d/comm", pid);
		if (stat(path, &st) || st.st_uid != getuid()) continue;
		FILE *f = fopen(path, "re");
		if (!f) continue;
		if (fgets(name, sizeof name, f) && !strcmp(name, "swaylock\n")) { count++; if (sig) kill(pid, sig); }
		fclose(f);
	}
	if (d) closedir(d);
	return count;
}
static int lock_unit_up(void) { return RUN(3, "systemctl", "--user", "-q", "is-active", "niri-lock.service") == 0; }
/* What niri itself told logind: 1 locked, 0 not locked, -1 unknown. The unit alone does not tell: after an unlock,
 * a password check that is still running keeps it up for some seconds, although nothing is locked any more. */
static int locked_hint(void)
{
	char path[96], line[64], id[32] = "", answer[16];
	const char *dir = getenv("XDG_RUNTIME_DIR");
	snprintf(path, sizeof path, "%s/niri-desktop.env", dir ? dir : "");
	FILE *f = fopen(path, "re");
	while (f && fgets(line, sizeof line, f)) sscanf(line, "XDG_SESSION_ID=%31[A-Za-z0-9]", id);
	if (f) fclose(f);
	if (!*id || RUN_OUT(3, answer, "loginctl", "show-session", id, "-p", "LockedHint", "--value")) return -1;
	return !strncmp(answer, "yes", 3) ? 1 : !strncmp(answer, "no", 2) ? 0 : -1;
}
int screen_locked(void) { int h = locked_hint(); return h >= 0 ? h : lock_unit_up(); }
/* The unit runs "swaylock -f", so it is up only once the screen is really locked. While another
 * tty is in front niri cannot confirm that; swaylock then goes on waiting. */
int lock_screen(void)
{
	if (locked_hint() == 0 && lock_unit_up()) RUN(6, "systemctl", "--user", "stop", "niri-lock.service"); /* left over: with it, "start" would do nothing */
	int r = RUN(6, "systemctl", "--user", "start", "niri-lock.service");
	if (r == 0) return 0;
	int h = r > 0 ? locked_hint() : 0;
	if (h > 0 || (h < 0 && swaylocks(0))) return 0; /* the user locked it with the keyboard */
	LOG("the screen is not locked yet");
	return -1;
}
void lock_later(void) { RUN(3, "systemctl", "--user", "--no-block", "start", "niri-lock.service"); }
/* swaylock's own way of unlocking from outside. Only called after the right password was given. */
void unlock_screen(void)
{
	if (swaylocks(SIGUSR1)) for (int i = 0; i < 200 && swaylocks(0); i++) usleep(10000);
}

/* The key ring daemon has to listen before the password is checked: PAM then hands it the password. */
void keyring_ready(void)
{
	struct sockaddr_un a = { AF_UNIX, "" };
	const char *dir = getenv("XDG_RUNTIME_DIR");
	if (!dir) return;
	snprintf(a.sun_path, sizeof a.sun_path, "%s/keyring/control", dir);
	int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (fd < 0) return;
	int there = connect(fd, (struct sockaddr *)&a, sizeof a) == 0;
	close(fd);
	if (!there) RUN(8, "systemctl", "--user", "restart", "gnome-keyring-daemon.socket");
}
