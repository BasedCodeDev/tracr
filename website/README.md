# Tracr website

The landing page is a static site. Serve `website/public/` from the repository root with Python 3.

```sh
python3 -m http.server --bind 127.0.0.1 --directory website/public 8000
```

Open [localhost:8000](http://localhost:8000). Publish the contents of `website/public/` to a static host. The walkthrough uses captures of Tracr running with isolated sample repositories with numbered projects and worktrees. The demo follows a session in Project 1’s Worktree 1 through Projects, Sessions, Git, and F5 preview.
