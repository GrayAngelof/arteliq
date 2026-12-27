# Optional template for the administrator. No rules are installed by the Arteliq application.
Defaults!/usr/local/sbin/artel-root env_reset, !setenv
@USER@ ALL=(root) NOPASSWD: /usr/local/sbin/artel-root *
