#include <lauxlib.h>
#include <errno.h>
#include <stddef.h>
#include <stdbool.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define SHORTCUT_SOCKET "aqelio.shortcut_socket"

struct shortcut_socket {
    int fd;
    struct sockaddr_un address;
    socklen_t address_len;
};

static void disconnect(struct shortcut_socket *socket)
{
    if (socket->fd >= 0) {
        close(socket->fd);
        socket->fd = -1;
    }
}

static int shortcut_close(lua_State *lua)
{
    disconnect(luaL_checkudata(lua, 1, SHORTCUT_SOCKET));
    return 0;
}

static bool open_socket(struct shortcut_socket *peer)
{
    peer->fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (peer->fd < 0)
        return false;
    if (connect(peer->fd, (struct sockaddr *)&peer->address, peer->address_len) == 0)
        return true;
    disconnect(peer);
    return false;
}

static int shortcut_send(lua_State *lua)
{
    struct shortcut_socket *peer = luaL_checkudata(lua, 1, SHORTCUT_SOCKET);
    size_t length;
    const char *packet = luaL_checklstring(lua, 2, &length);
    bool begins_shortcut = lua_toboolean(lua, 3);

    if (peer->fd >= 0 && begins_shortcut) {
        char unused;
        // A closed peer can survive locally until the next key press. The
        // daemon sends no data, so a nonblocking EOF probe can drop it first.
        ssize_t peeked = recv(peer->fd, &unused, 1, MSG_PEEK);
        if (peeked == 0 || (peeked < 0 && errno != EAGAIN && errno != EINTR))
            disconnect(peer);
    }
    if (peer->fd < 0 && (!begins_shortcut || !open_socket(peer))) {
        lua_pushboolean(lua, false);
        return 1;
    }

    // A short write cannot be retried here. Closing the stream lets the daemon
    // discard the partial line and cancel any push-to-talk from this sender.
    bool delivered = send(peer->fd, packet, length, MSG_NOSIGNAL) == (ssize_t)length;
    if (!delivered)
        disconnect(peer);
    lua_pushboolean(lua, delivered);
    return 1;
}

static int shortcut_new(lua_State *lua)
{
    size_t length;
    const char *path = luaL_checklstring(lua, 1, &length);
    struct shortcut_socket *peer = lua_newuserdatauv(lua, sizeof(*peer), 0);
    *peer = (struct shortcut_socket){.fd = -1, .address.sun_family = AF_UNIX};
    if (!length || length >= sizeof(peer->address.sun_path) || memchr(path, '\0', length))
        return luaL_argerror(lua, 1, "invalid shortcut socket path");
    memcpy(peer->address.sun_path, path, length);
    peer->address_len = offsetof(struct sockaddr_un, sun_path) + length + 1;
    luaL_setmetatable(lua, SHORTCUT_SOCKET);
    return 1;
}

int luaopen_aqelio_shortcuts(lua_State *lua)
{
    if (luaL_newmetatable(lua, SHORTCUT_SOCKET)) {
        lua_pushcfunction(lua, shortcut_close);
        lua_setfield(lua, -2, "__gc");
        lua_newtable(lua);
        lua_pushcfunction(lua, shortcut_send);
        lua_setfield(lua, -2, "send");
        lua_setfield(lua, -2, "__index");
    }
    lua_pop(lua, 1);
    lua_pushcfunction(lua, shortcut_new);
    return 1;
}
