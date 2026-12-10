# Monitor local user managers

On `mts11`, set the following in the environment of the MCP service running as `monitoring-mcp`.

```ini
MCP_USER_ACCOUNTS=apps
```

For multiple managers, use a comma-separated list such as `apps,media`. Whitespace around entries in the allowlist is ignored. Account selectors are matched exactly. The keywords `system`, `user`, and `both` are reserved regardless of case, and the API recognizes them even with surrounding whitespace. A blank or unset allowlist disables explicit account selection. After an allowlist match, the server resolves the name in the local `/etc/passwd` database and constructs `unix:path=/run/user/<uid>/bus`.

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

The selected-account client uses uncached property reads with bus activation disabled. Its setup requires no `AddMatch`, `GetNameOwner`, `Introspect`, `Properties.GetAll`, or manager socket access.

### Property disclosure on mts11

**Use direct D-Bus property access only if the deployment accepts disclosure of other readable properties on every object it grants.** Standard D-Bus XML policy matches message headers. It cannot match the interface and property arguments to `Properties.Get`. Even a rule limited to an exact service object permits other readable properties on that object, including its configured `Environment` values. A rule with no object path would extend that access to all objects owned by the systemd destination. [D-Bus XML policy reference](https://dbus.freedesktop.org/doc/dbus-daemon.1.html) · [systemd D-Bus API](https://www.freedesktop.org/software/systemd/man/262/org.freedesktop.systemd1.html)

If `monitoring-mcp` may read only the fields in the table, leave direct `Properties.Get` access ungranted. That deployment needs a separate relay that validates the target object, interface, and property before reading the property on behalf of the monitoring identity. The current direct client does not implement a relay transport.

If the maintainer accepts disclosure for particular objects, Ansible can generate exact `send_path` rules for those units and their inspected dependencies. A service listing with `"name_contains": "audiobookshelf.service"` can use this rule when Audiobookshelf is the only match. Listings that read properties on other units require additional approved paths. This example shows the fixed path for Audiobookshelf alongside the connection and manager method rules.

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
         send_path="/org/freedesktop/systemd1/unit/audiobookshelf_2eservice"
         send_interface="org.freedesktop.DBus.Properties" send_member="Get"/>
</policy>
```

On a systemd host with the policy in place, the smoke script also checks selected-account service and timer listings when started as the monitoring identity with `SMOKE_USER_ACCOUNT=apps`. Use the example status call above to inspect Audiobookshelf.
