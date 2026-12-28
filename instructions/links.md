# Links

The owner can open two web pages from this box in their own browser. When you ask for a look, copy the finished link into your message exactly as it is here:

- `{review}` shows port 4966. Use it for difit.
- `{preview}` shows port 8080. Use it for a web prototype, or for a GTK app through `run-broadway`.

Serve on `127.0.0.1` at exactly that port. Check that the page answers before you send its link, and keep it running until the owner is done. A link always shows what runs now, so say so if you replace something the owner may still be looking at. For your own checks use other ports, such as `BROADWAY_PORT=8081` for `run-broadway`.

Pages work without cookies there, and must not suppress the `Referer` header: without it, their own files and subpages are refused, although they work inside the box. Whoever has a link can control what runs behind it, so put it nowhere but in your messages to the owner.
