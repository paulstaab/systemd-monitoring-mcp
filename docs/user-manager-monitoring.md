# Monitor local user managers

On `mts11`, set the following in the environment of the MCP service running as `monitoring-mcp`.

```ini
MCP_USER_ACCOUNTS=apps
```

For multiple managers, use a comma-separated list such as `apps,media`. Surrounding whitespace is ignored. Account names are matched exactly, with `system`, `user`, and `both` reserved. A blank or unset allowlist disables explicit account selection. After an allowlist match, the server resolves the name in the local `/etc/passwd` database and constructs `unix:path=/run/user/<uid>/bus`.

Each of `list_services`, `list_timers`, and `get_unit_status` requires `scope`. Use `"system"` for the system manager, `"user"` for the MCP process's own session bus, or a configured name such as `"apps"`. The tools reject `"both"`.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_unit_status","arguments":{"scope":"apps","unit":"audiobookshelf.service"}}}
```

Selected user records have `"scope": "user"` and `"account": "apps"`. Listings also report the account when filters yield an empty result. Selected unit status reports live state and direct dependency failures. Its `recent_transitions` array is empty. Each selected-account request has a five-second deadline for lookup, connection, and D-Bus reads.

Account lookup, socket, connection, and authorization failures share JSON-RPC code `-32602` with `error.data` equal to `{"code":"user_scope_unavailable","message":"Requested user scope is unavailable","details":{}}`. The server logs the underlying failure.

## D-Bus allowlist for the Ansible deployment

On each monitored account's **session bus**, allow the following for the connecting identity `monitoring-mcp`. The client authenticates as that identity using Unix credentials with SASL `AUTH EXTERNAL`, negotiates Unix FD support with `NEGOTIATE_UNIX_FD`, and sends `BEGIN`. It then registers with the broker using `Hello`. Permit normal solicited method returns and error replies from the broker and systemd.

| Destination | Object path | Interface | Method | Body |
|---|---|---|---|---|
| `org.freedesktop.DBus` | `/org/freedesktop/DBus` | `org.freedesktop.DBus` | `Hello` | Empty. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1` | `org.freedesktop.systemd1.Manager` | `GetUnit` | One unit name, including direct dependencies of the inspected unit. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1` | `org.freedesktop.systemd1.Manager` | `ListUnits` | Empty. Used by the two listing tools. |
| `org.freedesktop.systemd1` | `/org/freedesktop/systemd1/unit/<escaped-unit-name>` | `org.freedesktop.DBus.Properties` | `Get` | Two strings, the target interface and one property name from the table below. |

The unit path comes from `GetUnit` or `ListUnits`. For example, the path for `audiobookshelf.service` is `/org/freedesktop/systemd1/unit/audiobookshelf_2eservice`.

| Target interface in `Properties.Get` | Properties used |
|---|---|
| `org.freedesktop.systemd1.Unit` | `Description`, `LoadState`, `ActiveState`, `SubState`, `Requires`, `Wants`, `UnitFileState`, `ActiveEnterTimestamp` |
| `org.freedesktop.systemd1.Service` | `MainPID`, `ExecMainStatus`, `Result` |
| `org.freedesktop.systemd1.Timer` | `NextElapseUSecRealtime`, `LastTriggerUSec`, `Unit`, `Persistent`, `Result` |

The existing `GetUnit` permission can be reused. Add `ListUnits` and `Properties.Get`, and retain `Hello` and solicited replies. The selected-account client uses uncached property reads with bus activation disabled. Its setup requires no `AddMatch`, `GetNameOwner`, `Introspect`, `Properties.GetAll`, or manager socket access.

Standard D-Bus XML policy matches message headers. It cannot match the two arguments to `Properties.Get` or express a unit-path prefix with `send_path`. For a fixed inventory, generate exact-path `Get` rules for the monitored units and their inspected dependencies. For dynamic listings across all loaded service and timer units, a destination/interface/member rule without `send_path` covers their changing paths and grants `Get` for other systemd properties too. Scope the rule to `monitoring-mcp` on the intended account bus. [D-Bus XML policy reference](https://dbus.freedesktop.org/doc/dbus-daemon.1.html) · [systemd D-Bus API](https://www.freedesktop.org/software/systemd/man/256/org.freedesktop.systemd1.html)

The minimum outgoing method rules for dynamic listings are:

```xml
<policy user="monitoring-mcp">
  <allow send_type="method_call" send_destination="org.freedesktop.DBus"
         send_path="/org/freedesktop/DBus" send_interface="org.freedesktop.DBus"
         send_member="Hello"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1" send_interface="org.freedesktop.systemd1.Manager"
         send_member="GetUnit"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_path="/org/freedesktop/systemd1" send_interface="org.freedesktop.systemd1.Manager"
         send_member="ListUnits"/>
  <allow send_type="method_call" send_destination="org.freedesktop.systemd1"
         send_interface="org.freedesktop.DBus.Properties" send_member="Get"/>
</policy>
```


On a systemd host with the policy in place, the smoke script also checks selected-account service and timer listings when started as the monitoring identity with `SMOKE_USER_ACCOUNT=apps`. Use the example status call above to inspect Audiobookshelf.
