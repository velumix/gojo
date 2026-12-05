package app

import "testing"

func TestDetectMode(t *testing.T) {
	cases := []struct {
		args []string
		want string
	}{
		{nil, "proxy"},
		{[]string{"--help"}, "help"},
		{[]string{"pull", "--help"}, "help"},
		{[]string{"--version"}, "version"},
		{[]string{"--watch", "--no-tray"}, "watch"},
		{[]string{"pull", "./place"}, "pull"},
		{[]string{"--diff", "./place"}, "diff"},
		{[]string{"push", "./place", "--dry-run"}, "push"},
		{[]string{"--sync", "./place", "--pull-first"}, "sync"},
		{[]string{"tree", "--scripts-only"}, "tree"},
		{[]string{"search", "RemoteEvent"}, "search"},
		{[]string{"run", "script.luau"}, "run"},
		{[]string{"--snapshot", ".", "--label", "v1"}, "snapshot"},
		{[]string{"--restore", ".", "--snapshot", "latest"}, "restore"},
		{[]string{"restore", ".", "--snapshot", "20261204-pre"}, "restore"},
		{[]string{"--studios"}, "studios"},
		{[]string{"doctor"}, "doctor"},
		{[]string{"--setup", "cursor", "--dry-run"}, "setup"},
		{[]string{"logs", "--lines", "20"}, "logs"},
		{[]string{"--update", "--check"}, "update"},
		{[]string{"update"}, "update"},
	}

	for _, tc := range cases {
		got := detectMode(tc.args)
		if got != tc.want {
			t.Errorf("detectMode(%v) = %q, want %q", tc.args, got, tc.want)
		}
	}
}
