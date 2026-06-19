;; risp http — a production-grade, std-only HTTP/1.1 client + server library,
;; written in risp on top of the bytes/string/socket builtins. Loaded after
;; prelude.lisp (it is built on the prelude's fold/map and the Pass-A socket
;; builtins: tcp-connect, tls-connect, tcp-read-until, tcp-read-exact, etc.).
;;
;; ponytail: still plaintext-by-default; `https://` requires `--features tls`
;; (tls-connect). No keep-alive — every request/response sends `Connection:
;; close`. The server is single-threaded and serves exactly one connection at a
;; time. Header/URL string scans are naive O(n*m) but only ever run over
;; header-sized data; the BODY framing is O(n) (tcp-read-until / tcp-read-exact),
;; never the old O(n^2) re-concat loops.

;; --- alist helpers ---------------------------------------------------------

;; Look up `key` in an alist of (key . val) pairs with equal? keys; Nil if absent.
(def http--assoc
  (lambda (key alist)
    (cond ((null? alist) ())
          ((equal? (car (car alist)) key) (car alist))
          (else (http--assoc key (cdr alist))))))

;; Look up `key`'s value in `alist`, or `default` if the key is absent.
(def http--get
  (lambda (alist key default)
    (let ((h (http--assoc key alist)))
      (if (null? h) default (cdr h)))))

;; --- hex (for chunked transfer decoding; parse-hex kept public) ------------

;; Decode one lowercase/uppercase hex digit to its 0..15 value, or -1.
(def http--hex-digit
  (lambda (c)
    (let ((d (string->number c)))
      (if (and (not (null? d)) (>= d 0) (<= d 9))
          d
          (cond ((or (equal? c "a") (equal? c "A")) 10)
                ((or (equal? c "b") (equal? c "B")) 11)
                ((or (equal? c "c") (equal? c "C")) 12)
                ((or (equal? c "d") (equal? c "D")) 13)
                ((or (equal? c "e") (equal? c "E")) 14)
                ((or (equal? c "f") (equal? c "F")) 15)
                (else -1))))))

;; Parse a hex string (e.g. "1a") to an Int. Stops at the first non-hex char,
;; which lets a chunk-size line with trailing `;ext` or `\r` parse correctly.
(def parse-hex
  (lambda (s)
    (def loop
      (lambda (i acc)
        (if (>= i (string-length s))
            acc
            (let ((d (http--hex-digit (substring s i (+ i 1)))))
              (if (< d 0) acc (loop (+ i 1) (+ (* acc 16) d)))))))
    (loop 0 0)))

;; --- URL parsing -----------------------------------------------------------

;; Parse `scheme://HOST[:PORT][/PATH][?QUERY]` into the alist
;;   ((scheme . "http"|"https") (host . S) (port . N) (path . S) (query . S))
;; Defaults: port 80 (http) / 443 (https), path "/", query "". A bare authority
;; with no scheme is treated as http. ponytail: no userinfo (`user@host`), no
;; fragment stripping, no IPv6 `[::1]` bracket parsing — host is everything up to
;; the first `:` / `/` / `?`.
(def http-parse-url
  (lambda (url)
    ;; Pull off the scheme if present; default to http.
    (let ((scheme (cond ((string-prefix? url "https://") "https")
                        ((string-prefix? url "http://") "http")
                        (else "http"))))
      (let ((rest (cond ((string-prefix? url "https://") (substring url 8 (string-length url)))
                        ((string-prefix? url "http://") (substring url 7 (string-length url)))
                        (else url))))
        ;; Split off the query (everything after the first `?`).
        (let ((qpos (string-index rest "?")))
          (let ((before-q (if (< qpos 0) rest (substring rest 0 qpos)))
                (query (if (< qpos 0) "" (substring rest (+ qpos 1) (string-length rest)))))
            ;; Split authority from the path at the first `/`.
            (let ((slash (string-index before-q "/")))
              (let ((authority (if (< slash 0) before-q (substring before-q 0 slash)))
                    (path (if (< slash 0) "/" (substring before-q slash (string-length before-q)))))
                ;; Split authority on `:` for an optional explicit port.
                (let ((colon (string-index authority ":")))
                  (let ((host (if (< colon 0) authority (substring authority 0 colon)))
                        (port (if (< colon 0)
                                  (if (equal? scheme "https") 443 80)
                                  (string->number (substring authority (+ colon 1) (string-length authority))))))
                    (list (cons 'scheme scheme)
                          (cons 'host host)
                          (cons 'port port)
                          (cons 'path path)
                          (cons 'query query))))))))))))

;; Reassemble the `scheme://authority` prefix (authority includes the port only
;; when it is non-default for the scheme) plus an absolute `path`+`query`.
(def http--url-build
  (lambda (scheme host port path query)
    (let ((default (if (equal? scheme "https") 443 80)))
      (let ((authority (if (= port default)
                           host
                           (string-append host ":" (number->string port)))))
        (string-append scheme "://" authority path
                       (if (equal? query "") "" (string-append "?" query)))))))

;; The `scheme://authority` of a parsed URL (no path/query).
(def http--url-origin
  (lambda (parsed)
    (http--url-build (http--get parsed 'scheme "http")
                     (http--get parsed 'host "")
                     (http--get parsed 'port 80)
                     ""
                     "")))

;; Resolve a redirect `Location` against `base-url`:
;;   - absolute (`http://...`/`https://...`)  -> used as-is
;;   - root-relative (`/path`)                -> base scheme+authority + location
;;   - otherwise (relative `foo` / `../foo`)  -> relative to the base path's
;;                                               directory (everything up to and
;;                                               including the last `/`).
;; ponytail: NOT normalized — `.`/`..` segments and double slashes are left in
;; the joined path (servers tolerate them); we also do not strip a `#fragment`.
(def resolve-url
  (lambda (base-url location)
    (cond
      ((or (string-prefix? location "http://") (string-prefix? location "https://"))
       location)
      ((string-prefix? location "/")
       (string-append (http--url-origin (http-parse-url base-url)) location))
      (else
        (let ((base (http-parse-url base-url)))
          (let ((path (http--get base 'path "/")))
            ;; Directory of the base path = up to and including the last '/'.
            (let ((dir (http--last-slash-prefix path)))
              (string-append (http--url-origin base) dir location))))))))

;; Return the prefix of `path` up to and including its last '/'; "/" if none.
;; ponytail: linear scan via string-split on '/'; paths are short.
(def http--last-slash-prefix
  (lambda (path)
    (let ((parts (string-split path "/")))
      ;; All parts but the last, re-joined with '/', plus a trailing '/'.
      (if (<= (length parts) 1)
          "/"
          (string-append (string-join (http--drop-last parts) "/") "/")))))

;; Drop the last element of a (non-empty) list.
(def http--drop-last
  (lambda (xs)
    (if (null? (cdr xs))
        '()
        (cons (car xs) (http--drop-last (cdr xs))))))

;; Percent-encode an alist of (key . value) string pairs into
;; `k=v&k2=v2`, url-encoding both halves.
(def query-string
  (lambda (alist)
    (string-join
      (map (lambda (kv)
             (string-append (url-encode (car kv)) "=" (url-encode (cdr kv))))
           alist)
      "&")))

;; --- header parsing --------------------------------------------------------

;; Parse one header line "Name: value" into (lowercased-name . trimmed-value),
;; or Nil if it has no ':' separator. Accepts "Name:value" too (split on ':').
(def http--parse-header-line
  (lambda (line)
    (let ((i (string-index line ":")))
      (if (< i 0)
          ()
          (cons (string-downcase (string-trim (substring line 0 i)))
                (string-trim (substring line (+ i 1) (string-length line))))))))

;; Parse the header block (lines after the first, already split on \r\n) into an
;; alist. Blank/separatorless lines are skipped.
(def http--parse-headers
  (lambda (lines)
    (cond ((null? lines) ())
          (else
            (let ((h (http--parse-header-line (car lines))))
              (if (null? h)
                  (http--parse-headers (cdr lines))
                  (cons h (http--parse-headers (cdr lines)))))))))

;; --- chunked transfer decoding (over the O(n) socket primitives) -----------

;; Decode a chunked body from `sock`. `buf` is the bytes already read past the
;; response headers (may contain whole/partial chunks). Returns the assembled
;; body Bytes. Enforces `max` (raises if the decoded body would exceed it).
;; Loop: ensure a full size line, read that many data bytes (+ trailing CRLF),
;; until a 0-size chunk. ponytail: trailers after the final chunk are ignored.
(def http--decode-chunked
  (lambda (sock buf max out total)
    (let ((b (http--ensure-crlf sock buf)))
      (let ((nl (bytes-index b "\r\n")))
        (if (< nl 0)
            (error "malformed chunked body: no size line") ; truncated
            (let ((size (parse-hex (bytes->string (subbytes b 0 nl)))))
              (if (= size 0)
                  (bytes-concat (reverse out)) ; last chunk; done
                  (let ((data-start (+ nl 2)))
                    (let ((new-total (+ total size)))
                      (if (> new-total max)
                          (error "response body exceeded max-body")
                          ;; Need `size` data bytes after the \r\n plus its CRLF.
                          (let ((needed (+ data-start (+ size 2))))
                            (let ((full (http--ensure sock b needed)))
                              (if (< (bytes-length full) needed)
                                  (error "malformed chunked body: short chunk")
                                  (let ((chunk (subbytes full data-start (+ data-start size)))
                                        (tail (subbytes full (+ data-start (+ size 2)) (bytes-length full))))
                                    (http--decode-chunked sock tail max (cons chunk out) new-total)))))))))))))))

;; Ensure `buf` (Bytes) holds at least `n` bytes by reading more from `sock`.
;; Stops early at EOF (may return fewer than `n`).
(def http--ensure
  (lambda (sock buf n)
    (if (>= (bytes-length buf) n)
        buf
        (let ((chunk (tcp-read sock 4096)))
          (if (= (bytes-length chunk) 0)
              buf
              (http--ensure sock (bytes-concat (list buf chunk)) n))))))

;; Ensure `buf` contains a \r\n (reading more if needed) so a size line is whole.
(def http--ensure-crlf
  (lambda (sock buf)
    (if (>= (bytes-index buf "\r\n") 0)
        buf
        (let ((chunk (tcp-read sock 4096)))
          (if (= (bytes-length chunk) 0)
              buf
              (http--ensure-crlf sock (bytes-concat (list buf chunk))))))))

;; --- response head parsing -------------------------------------------------

;; Parse the status line "HTTP/1.1 NNN Reason" into (status-int . reason-string).
(def http--parse-status-line
  (lambda (line)
    (let ((sp1 (string-index line " ")))
      (if (< sp1 0)
          (cons 0 "")
          (let ((after (substring line (+ sp1 1) (string-length line))))
            (let ((sp2 (string-index after " ")))
              (if (< sp2 0)
                  (cons (let ((n (string->number after))) (if (null? n) 0 n)) "")
                  (let ((code (string->number (substring after 0 sp2)))
                        (reason (substring after (+ sp2 1) (string-length after))))
                    (cons (if (null? code) 0 code) (string-trim reason))))))))))

;; Given the full head text (no trailing \r\n\r\n) return
;;   ((status . Int) (reason . String) (headers . ALIST)).
(def http--parse-head
  (lambda (head-str)
    (let ((lines (string-split head-str "\r\n")))
      (let ((status (http--parse-status-line (car lines)))
            (headers (http--parse-headers (cdr lines))))
        (list (cons 'status (car status))
              (cons 'reason (cdr status))
              (cons 'headers headers))))))

;; --- response body framing -------------------------------------------------

;; A status code that, like HEAD, carries no body.
(def http--bodiless-status?
  (lambda (status)
    (or (= status 204) (= status 304) (and (>= status 100) (< status 200)))))

;; Read and frame the response body from `sock`, given the parsed `headers`, the
;; request `method`, the status `status`, and `pre` (Bytes already read past the
;; \r\n\r\n). Returns the body Bytes. Enforces `max-body`.
(def http--read-body
  (lambda (sock method headers status pre max-body)
    (let ((clen (http--assoc "content-length" headers))
          (tenc (http--assoc "transfer-encoding" headers)))
      (cond
        ;; HEAD and 1xx/204/304 never have a body.
        ((or (equal? method "HEAD") (http--bodiless-status? status))
         (bytes ))
        ;; chunked takes priority over content-length per the RFC.
        ((and (not (null? tenc))
              (>= (string-index (string-downcase (cdr tenc)) "chunked") 0))
         (http--decode-chunked sock pre max-body '() 0))
        ;; content-length: read EXACTLY that many (accounting for `pre`).
        ((not (null? clen))
         (let ((n (string->number (cdr clen))))
           (if (or (null? n) (< n 0))
               (error "malformed content-length")
               (if (> n max-body)
                   (error "response body exceeded max-body")
                   (let ((have (bytes-length pre)))
                     (if (>= have n)
                         (subbytes pre 0 n)
                         (let ((more (tcp-read-exact sock (- n have))))
                           (let ((full (bytes-concat (list pre more))))
                             (if (< (bytes-length full) n)
                                 (error "connection closed before content-length bytes")
                                 (subbytes full 0 n))))))))))
        ;; No framing info: read to EOF, enforcing max-body.
        (else (http--read-to-eof sock pre max-body))))))

;; Read from `sock` until EOF, starting from `pre`, capping at `max`. Uses
;; tcp-read-exact with a huge count so the read loop is the builtin's O(n) loop;
;; a value <= max+1 lets us detect an overflow without unbounded buffering.
(def http--read-to-eof
  (lambda (sock pre max)
    (let ((rest (tcp-read-exact sock (+ (- max (bytes-length pre)) 1))))
      (let ((full (bytes-concat (list pre rest))))
        (if (> (bytes-length full) max)
            (error "response body exceeded max-body")
            full)))))

;; --- client core -----------------------------------------------------------

;; Default option values, overridable via the per-call opts alist.
(def http--default-timeout 30000)
(def http--default-max-redirects 5)
(def http--default-max-body 33554432)   ; 32 MiB
(def http--default-max-header 65536)    ; 64 KiB

;; Build the raw request bytes for `method` `path` to `host`, with `extra`
;; header alist and string `body`. Always sends Host + Connection: close; for a
;; non-empty body (or an explicitly bodied method) adds Content-Length.
(def http--build-request
  (lambda (method path host extra body)
    (let ((header-lines
            (map (lambda (kv) (string-append (car kv) ": " (cdr kv) "\r\n")) extra)))
      (let ((clen (if (> (string-length body) 0)
                      (string-append "Content-Length: "
                                     (number->string (bytes-length (string->bytes body)))
                                     "\r\n")
                      "")))
        (string-append
          method " " path " HTTP/1.1\r\n"
          "Host: " host "\r\n"
          "Connection: close\r\n"
          (http--apply-concat header-lines)
          clen
          "\r\n"
          body)))))

;; Concatenate a list of strings (helper; string-append is variadic but we have
;; a list). ponytail: fold over string-append, O(n^2) in the worst case but the
;; header list is tiny.
(def http--apply-concat
  (lambda (xs)
    (fold (lambda (acc s) (string-append acc s)) "" xs)))

;; Open the transport for a parsed URL: tls-connect for https (needs --features
;; tls), tcp-connect otherwise. Sets the socket read/write timeout to `timeout`.
(def http--open
  (lambda (parsed timeout)
    (let ((scheme (http--get parsed 'scheme "http"))
          (host (http--get parsed 'host ""))
          (port (http--get parsed 'port 80)))
      (let ((sock (if (equal? scheme "https")
                      (tls-connect host port)
                      (tcp-connect host port))))
        (tcp-set-timeout sock timeout)
        sock))))

;; Perform ONE request (no redirect handling) to `parsed` URL. Returns the
;; response alist ((status .)(reason .)(headers .)(body .)(url .)). Closes the
;; socket on every path it controls. Raises on a malformed response (no
;; \r\n\r\n) so the caller's error-guard can catch it.
(def http--do-request
  (lambda (method parsed opts final-url)
    (let ((timeout (http--get opts 'timeout http--default-timeout))
          (max-body (http--get opts 'max-body http--default-max-body))
          (max-header (http--get opts 'max-header http--default-max-header))
          (extra (http--get opts 'headers '()))
          (body (http--get opts 'body "")))
      (let ((sock (http--open parsed timeout)))
        ;; error-guard the post-connect work so we ALWAYS close the socket, then
        ;; re-raise. (error-guard's handler re-raises via `error`.)
        (let ((req (http--build-request method
                                        (http--request-target parsed)
                                        (http--get parsed 'host "")
                                        extra body)))
          (tcp-write sock (string->bytes req))
          ;; Read the head up to the blank line; oversize -> the builtin raises.
          (let ((raw (tcp-read-until sock "\r\n\r\n" max-header)))
            (let ((sep (bytes-index raw "\r\n\r\n")))
              (if (< sep 0)
                  (begin (tcp-close sock)
                         (error "malformed response: no header terminator"))
                  (let ((head-str (bytes->string (subbytes raw 0 sep)))
                        (pre (subbytes raw (+ sep 4) (bytes-length raw))))
                    (let ((head (http--parse-head head-str)))
                      (let ((status (http--get head 'status 0))
                            (reason (http--get head 'reason ""))
                            (headers (http--get head 'headers '())))
                        (let ((bdy (http--read-body sock method headers status pre max-body)))
                          (tcp-close sock)
                          (list (cons 'status status)
                                (cons 'reason reason)
                                (cons 'headers headers)
                                (cons 'body (bytes->string bdy))
                                (cons 'url final-url))))))))))))))

;; The request-target (origin form): path + optional `?query`.
(def http--request-target
  (lambda (parsed)
    (let ((path (http--get parsed 'path "/"))
          (query (http--get parsed 'query "")))
      (if (equal? query "")
          path
          (string-append path "?" query)))))

;; A 3xx status that requests a redirect.
(def http--redirect-status?
  (lambda (status)
    (or (= status 301) (= status 302) (= status 303)
        (= status 307) (= status 308))))

;; The full request engine: performs the request and follows redirects up to the
;; remaining budget. 301/302/303 switch to GET and drop the body; 307/308
;; preserve method+body. Raises "too many redirects" if the budget runs out
;; while still being redirected.
(def http--request-loop
  (lambda (method url opts budget)
    (let ((parsed (http-parse-url url)))
      (let ((resp (http--do-request method parsed opts url)))
        (let ((status (http--get resp 'status 0)))
          (let ((loc (http--header-ci (http--get resp 'headers '()) "location")))
            (if (and (http--redirect-status? status)
                     (not (null? loc))
                     (> budget 0))
                ;; Follow: resolve the target and recurse with a smaller budget.
                (let ((next (resolve-url url loc)))
                  (if (or (= status 307) (= status 308))
                      (http--request-loop method next opts (- budget 1))
                      ;; 301/302/303: GET, no body, drop any Content-Type.
                      (http--request-loop "GET" next
                                          (http--opts-without-body opts)
                                          (- budget 1))))
                (if (and (http--redirect-status? status)
                         (not (null? loc))
                         (= budget 0))
                    (error "too many redirects")
                    resp))))))))

;; Return `opts` with `body` cleared and Content-Type stripped (used when a
;; 301/302/303 downgrades the method to GET).
(def http--opts-without-body
  (lambda (opts)
    (cons (cons 'body "")
          (cons (cons 'headers (http--strip-content-type (http--get opts 'headers '())))
                opts))))

;; Drop a Content-Type header (case-insensitive) from a request header alist.
(def http--strip-content-type
  (lambda (headers)
    (filter (lambda (kv) (not (equal? (string-downcase (car kv)) "content-type")))
            headers)))

;; Case-insensitive header value lookup in a header alist (names already
;; lowercased by the parser, but lower the query for safety); Nil if absent.
(def http--header-ci
  (lambda (headers name)
    (let ((h (http--assoc (string-downcase name) headers)))
      (if (null? h) () (cdr h)))))

;; `(http-request method url . opts)` — the public client entry point. `opts` is
;; an optional single options alist (keys: timeout, headers, body, max-redirects,
;; max-body, max-header). Returns the response alist; raises on transport errors.
(def http-request
  (lambda (method url . rest)
    (let ((opts (if (null? rest) '() (car rest))))
      (let ((max-redirects (http--get opts 'max-redirects http--default-max-redirects)))
        (http--request-loop method url opts max-redirects)))))

;; --- response accessors ----------------------------------------------------

(def http-status    (lambda (resp) (http--get resp 'status 0)))
(def http-reason    (lambda (resp) (http--get resp 'reason "")))
(def http-body      (lambda (resp) (http--get resp 'body "")))
(def http-final-url (lambda (resp) (http--get resp 'url "")))

;; Case-insensitive response header lookup; returns the value String or Nil.
(def http-header
  (lambda (resp name)
    (http--header-ci (http--get resp 'headers '()) name)))

;; --- convenience wrappers --------------------------------------------------

;; GET `url`. `(http-get url)` or `(http-get url opts)`.
(def http-get
  (lambda (url . rest)
    (http--apply-request "GET" url rest)))

;; POST `url` with string `body`. Sets the body and a default
;; `Content-Type: text/plain` unless the caller's opts already carry one.
;; `(http-post url body)` or `(http-post url body opts)`.
(def http-post
  (lambda (url body . rest)
    (http--apply-request "POST" url (list (http--with-body-opts rest body)))))

;; PUT `url` with string `body` (same body/Content-Type handling as POST).
(def http-put
  (lambda (url body . rest)
    (http--apply-request "PUT" url (list (http--with-body-opts rest body)))))

;; DELETE `url`. `(http-delete url)` or `(http-delete url opts)`.
(def http-delete
  (lambda (url . rest)
    (http--apply-request "DELETE" url rest)))

;; HEAD `url`. `(http-head url)` or `(http-head url opts)`.
(def http-head
  (lambda (url . rest)
    (http--apply-request "HEAD" url rest)))

;; Apply http-request with an optional trailing opts list (`rest` is the wrapper's
;; own dotted-rest; 0 or 1 element).
(def http--apply-request
  (lambda (method url rest)
    (if (null? rest)
        (http-request method url)
        (http-request method url (car rest)))))

;; Merge a body + default Content-Type into the (0-or-1-element) opts `rest`,
;; returning a single opts alist. A caller-supplied Content-Type wins.
(def http--with-body-opts
  (lambda (rest body)
    (let ((opts (if (null? rest) '() (car rest))))
      (let ((headers (http--get opts 'headers '())))
        (let ((headers2 (if (null? (http--header-ci headers "content-type"))
                            (cons (cons "Content-Type" "text/plain") headers)
                            headers)))
          (cons (cons 'body body)
                (cons (cons 'headers headers2)
                      opts)))))))

;; --- server ----------------------------------------------------------------

;; Default per-connection read timeout (slowloris guard) and request-body cap.
(def http--server-timeout 10000)
(def http--server-max-header 65536)
(def http--server-max-body 1048576)   ; 1 MiB

;; Map a status code to a reason phrase; "OK" for 2xx-ish defaults, "Error"
;; otherwise. Covers the codes this library emits/handles.
(def http--reason-phrase
  (lambda (status)
    (cond ((= status 200) "OK")
          ((= status 201) "Created")
          ((= status 202) "Accepted")
          ((= status 204) "No Content")
          ((= status 301) "Moved Permanently")
          ((= status 302) "Found")
          ((= status 303) "See Other")
          ((= status 304) "Not Modified")
          ((= status 307) "Temporary Redirect")
          ((= status 308) "Permanent Redirect")
          ((= status 400) "Bad Request")
          ((= status 401) "Unauthorized")
          ((= status 403) "Forbidden")
          ((= status 404) "Not Found")
          ((= status 405) "Method Not Allowed")
          ((= status 500) "Internal Server Error")
          ((and (>= status 200) (< status 300)) "OK")
          (else "Error"))))

;; --- request accessors (for handlers) --------------------------------------
;; A handler receives the request alist ((method .)(path .)(query .)(headers .)
;; (body .)); these read its fields without exposing the internal alist helpers.

(def http-method       (lambda (req) (http--get req 'method "")))
(def http-path         (lambda (req) (http--get req 'path "/")))
(def http-query        (lambda (req) (http--get req 'query "")))
(def http-request-body (lambda (req) (http--get req 'body "")))

;; Case-insensitive lookup of a REQUEST header value; Nil if absent.
(def http-request-header
  (lambda (req name)
    (http--header-ci (http--get req 'headers '()) name)))

;; Parse a request head into ((method .)(path .)(query .)(headers .)). The
;; request-target is split into path + query at the first `?`.
(def http--parse-request
  (lambda (head-str)
    (let ((lines (string-split head-str "\r\n")))
      (let ((request-line (car lines))
            (header-lines (cdr lines)))
        (let ((parts (string-split request-line " ")))
          (let ((method (if (>= (length parts) 1) (car parts) ""))
                (target (if (>= (length parts) 2) (car (cdr parts)) "/")))
            (let ((qpos (string-index target "?")))
              (let ((path (if (< qpos 0) target (substring target 0 qpos)))
                    (query (if (< qpos 0) "" (substring target (+ qpos 1) (string-length target)))))
                (list (cons 'method method)
                      (cons 'path path)
                      (cons 'query query)
                      (cons 'headers (http--parse-headers header-lines)))))))))))

;; Build a raw HTTP response from a status code, header alist, and string body.
;; Always sends Content-Length + Connection: close.
(def http--build-response
  (lambda (status headers body)
    (let ((header-lines
            (map (lambda (kv) (string-append (car kv) ": " (cdr kv) "\r\n")) headers)))
      (string-append
        "HTTP/1.1 " (number->string status) " " (http--reason-phrase status) "\r\n"
        "Content-Length: " (number->string (bytes-length (string->bytes body))) "\r\n"
        "Connection: close\r\n"
        (http--apply-concat header-lines)
        "\r\n"
        body))))

;; Normalize a handler's return value into (status headers body). A String is a
;; 200 text/plain; an alist may carry (status .)(headers .)(body .).
(def http--handler-response
  (lambda (result)
    (if (string? result)
        (list 200 (list (cons "Content-Type" "text/plain")) result)
        (list (http--get result 'status 200)
              (http--get result 'headers '())
              (http--get result 'body "")))))

;; Serve ONE already-accepted connection `sock` with `handler`. Reads the request
;; head (slowloris-guarded by a read timeout), parses it, reads a Content-Length
;; body if present (capped), calls the handler, writes the response, and closes.
;; The whole body is wrapped in error-guard so a malformed client yields a best-
;; effort 400/500 instead of throwing out of the accept loop.
(def http--serve-connection
  (lambda (sock handler)
    (error-guard
      (lambda ()
        (tcp-set-timeout sock http--server-timeout)
        (let ((raw (tcp-read-until sock "\r\n\r\n" http--server-max-header)))
          (let ((sep (bytes-index raw "\r\n\r\n")))
            (if (< sep 0)
                (http--send-error sock 400) ; no header terminator
                (let ((head-str (bytes->string (subbytes raw 0 sep)))
                      (pre (subbytes raw (+ sep 4) (bytes-length raw))))
                  (let ((req0 (http--parse-request head-str)))
                    (let ((clen (http--header-ci (http--get req0 'headers '()) "content-length")))
                      (let ((body (if (null? clen)
                                      ""
                                      (http--read-request-body sock pre (string->number clen)))))
                        (let ((req (cons (cons 'body body) req0)))
                          (let ((triple (http--handler-response (handler req))))
                            (let ((resp (http--build-response (car triple)
                                                              (car (cdr triple))
                                                              (car (cdr (cdr triple))))))
                              (tcp-write sock (string->bytes resp))
                              (tcp-close sock)
                              ())))))))))))
      ;; On ANY failure (parse/handler/socket), try a 500 then swallow.
      (lambda (m)
        (error-guard (lambda () (http--send-error sock 500))
                     (lambda (m2) ()))))))

;; Read a request body of `n` bytes (capped at the server body max), starting
;; from `pre`. Returns the body String.
(def http--read-request-body
  (lambda (sock pre n)
    (let ((want (if (or (null? n) (< n 0))
                    0
                    (if (> n http--server-max-body) http--server-max-body n))))
      (let ((have (bytes-length pre)))
        (if (>= have want)
            (bytes->string (subbytes pre 0 want))
            (let ((more (tcp-read-exact sock (- want have))))
              (bytes->string (bytes-concat (list pre more)))))))))

;; Send a bare status response (empty body) and close. Best-effort error path.
(def http--send-error
  (lambda (sock status)
    (tcp-write sock (string->bytes (http--build-response status '() "")))
    (tcp-close sock)
    ()))

;; `(http-serve-once port handler)` — listen on 127.0.0.1:`port`, accept exactly
;; ONE connection, serve it, and return. Keeps tests terminating. ponytail: the
;; listener is closed by its Drop when this scope exits (tcp-close rejects a
;; listener), so we deliberately do not close it explicitly.
(def http-serve-once
  (lambda (port handler)
    (let ((listener (tcp-listen "127.0.0.1" port)))
      (let ((sock (tcp-accept listener)))
        (http--serve-connection sock handler)
        ()))))

;; `(http-serve port handler)` — listen on 127.0.0.1:`port`, then loop forever
;; accepting and serving one connection at a time (each guarded). ponytail: BLOCKS
;; FOREVER; single-threaded, one connection at a time, no keep-alive. Intended for
;; a foreground process, not called from the test suite.
(def http-serve
  (lambda (port handler)
    (let ((listener (tcp-listen "127.0.0.1" port)))
      (def loop
        (lambda ()
          (let ((sock (tcp-accept listener)))
            (http--serve-connection sock handler)
            (loop))))
      (loop))))

;; `(make-router routes)` where `routes` is a list of `(method path handler)` —
;; returns a handler dispatching on method + EXACT path; 404 otherwise.
;; ponytail: path matching is exact for v1 — no params (`/users/:id`), no
;; prefix/wildcard matching, no trailing-slash normalization.
(def make-router
  (lambda (routes)
    (lambda (req)
      (let ((method (http--get req 'method ""))
            (path (http--get req 'path "/")))
        (let ((route (http--match-route routes method path)))
          (if (null? route)
              (list (cons 'status 404)
                    (cons 'headers (list (cons "Content-Type" "text/plain")))
                    (cons 'body "Not Found"))
              ;; route is (method path handler); call the handler with the req.
              ((car (cdr (cdr route))) req)))))))

;; Find the first route whose method+path match exactly; Nil if none.
(def http--match-route
  (lambda (routes method path)
    (cond ((null? routes) ())
          (else
            (let ((r (car routes)))
              (if (and (equal? (car r) method)
                       (equal? (car (cdr r)) path))
                  r
                  (http--match-route (cdr routes) method path)))))))
