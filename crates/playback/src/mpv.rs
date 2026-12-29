//! Thin safe wrapper over the libmpv client handle and `mpv_node` values.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use crate::Error;
use crate::ffi;

/// Owns an initialized `mpv_handle`; dropping it runs `mpv_terminate_destroy`.
///
/// Drop order matters: the render context and the event thread each hold an
/// `Arc<Mpv>`, so the handle is destroyed only after both are gone.
pub(crate) struct Mpv(*mut ffi::mpv_handle);

// SAFETY: the libmpv client API is documented as fully thread-safe; the
// handle stays valid until `Drop`, which needs exclusive ownership.
unsafe impl Send for Mpv {}
// SAFETY: as above, every client API function may be called concurrently.
unsafe impl Sync for Mpv {}

impl Mpv {
    /// Creates an uninitialized handle. Options must be set before `initialize`.
    pub fn create() -> Result<Self, Error> {
        // SAFETY: no preconditions; returns NULL on failure.
        let handle = unsafe { ffi::mpv_create() };
        if handle.is_null() {
            return Err(Error::Init(
                "mpv_create failed (libmpv requires LC_NUMERIC to be \"C\")".into(),
            ));
        }
        Ok(Self(handle))
    }

    pub fn raw(&self) -> *mut ffi::mpv_handle {
        self.0
    }

    pub fn set_option(&self, name: &str, value: &str) -> Result<(), Error> {
        let (name, value) = (cstring(name)?, cstring(value)?);
        // SAFETY: valid handle and NUL-terminated strings that outlive the call.
        check(unsafe { ffi::mpv_set_option_string(self.0, name.as_ptr(), value.as_ptr()) })
    }

    /// Synchronous on the event thread, before publishing the new video target.
    pub fn set_color_option(&self, name: &str, value: &str) -> Result<(), Error> {
        let (name, value) = (cstring(name)?, cstring(value)?);
        // SAFETY: initialized handle and NUL-terminated strings live through the call.
        check(unsafe { ffi::mpv_set_property_string(self.0, name.as_ptr(), value.as_ptr()) })
    }

    pub fn initialize(&self) -> Result<(), Error> {
        // SAFETY: valid handle; called once.
        check(unsafe { ffi::mpv_initialize(self.0) }).map_err(|e| Error::Init(e.to_string()))
    }

    /// Synchronous reads are limited to initialization and the event thread.
    pub fn property(&self, name: &CStr) -> Option<String> {
        // SAFETY: the initialized handle and property name are valid for the call.
        let value = unsafe { ffi::mpv_get_property_string(self.0, name.as_ptr()) };
        if value.is_null() {
            return None;
        }
        // SAFETY: mpv returns an owned NUL-terminated string. Copy it before freeing it.
        let result = unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: the allocation came from mpv_get_property_string and is freed once.
        unsafe { ffi::mpv_free(value.cast()) };
        Some(result)
    }

    pub fn register_load_hook(&self) -> Result<(), Error> {
        // SAFETY: valid handle and static hook name. The event thread handles
        // this hook before mpv opens each playlist entry.
        check(unsafe { ffi::mpv_hook_add(self.0, 0, c"on_load".as_ptr(), 0) })
    }

    /// Deliver warnings to the event thread. It only checks them for a failed
    /// request, because they can contain the media URL.
    pub fn receive_warnings(&self) -> Result<(), Error> {
        // SAFETY: valid handle and static C string.
        check(unsafe { ffi::mpv_request_log_messages(self.0, c"warn".as_ptr()) })
    }

    pub fn load_position(&self, seconds: f64) -> Result<(), Error> {
        let position = cstring(&seconds.to_string())?;
        // SAFETY: both strings are valid during this synchronous hook call.
        check(unsafe {
            ffi::mpv_set_property_string(
                self.0,
                c"file-local-options/start".as_ptr(),
                position.as_ptr(),
            )
        })
    }

    /// Unload the current entry without discarding any.
    pub fn idle_playlist(&self) -> Result<(), Error> {
        self.command(0, &["stop", "keep-playlist"])
    }

    /// Never start a request with missing file options or for a stale entry.
    pub fn reject_load(&self) {
        // SAFETY: the hook permits changing this property before opening the file.
        unsafe {
            ffi::mpv_set_property_string(self.0, c"stream-open-filename".as_ptr(), c"".as_ptr())
        };
    }

    /// Queues a command; its result arrives as a `COMMAND_REPLY` event tagged `reply`.
    pub fn command(&self, reply: u64, args: &[&str]) -> Result<(), Error> {
        let mut node = OwnedNode::new(&[], args)?;
        // SAFETY: the node tree is fully owned by `node` and outlives the call;
        // mpv parses (copies) the arguments before returning.
        check(unsafe { ffi::mpv_command_node_async(self.0, reply, &mut node.node) })
    }

    /// Queues a property write from its string form (parsed like an option value).
    pub fn set_string(&self, name: &str, value: &str) -> Result<(), Error> {
        let (name, value) = (cstring(name)?, cstring(value)?);
        let mut data = value.as_ptr();
        // SAFETY: `data` points at a valid C string; mpv copies the value.
        check(unsafe {
            ffi::mpv_set_property_async(
                self.0,
                0,
                name.as_ptr(),
                ffi::FORMAT_STRING,
                (&raw mut data).cast::<c_void>(),
            )
        })
    }

    /// Set a list or map synchronously while the on_load hook holds the file.
    pub fn load_option(&self, name: &CStr, keys: &[&str], values: &[&str]) -> Result<(), Error> {
        let mut node = OwnedNode::new(keys, values)?;
        // SAFETY: the node tree is owned by `node` for the call; mpv copies it.
        check(unsafe {
            ffi::mpv_set_property(
                self.0,
                name.as_ptr(),
                ffi::FORMAT_NODE,
                (&raw mut node.node).cast::<c_void>(),
            )
        })
    }

    pub fn observe(&self, id: u64, name: &CStr, format: c_int) -> Result<(), Error> {
        // SAFETY: valid handle and static C string.
        check(unsafe { ffi::mpv_observe_property(self.0, id, name.as_ptr(), format) })
    }

    /// Interrupts a blocking `mpv_wait_event`.
    pub fn wakeup(&self) {
        // SAFETY: valid handle.
        unsafe { ffi::mpv_wakeup(self.0) }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: last reference; no thread uses the handle any more and the
        // render context (which holds an `Arc<Mpv>`) has been freed.
        unsafe { ffi::mpv_terminate_destroy(self.0) }
    }
}

pub(crate) fn error_string(code: c_int) -> String {
    // SAFETY: returns a static string for any input.
    unsafe { CStr::from_ptr(ffi::mpv_error_string(code)) }
        .to_string_lossy()
        .into_owned()
}

fn check(code: c_int) -> Result<(), Error> {
    if code < 0 {
        Err(Error::Mpv(error_string(code)))
    } else {
        Ok(())
    }
}

pub(crate) fn cstring(s: &str) -> Result<CString, Error> {
    CString::new(s).map_err(|_| Error::InvalidArgument)
}

/// A self-contained `mpv_node` string array (no keys) or string map.
struct OwnedNode {
    node: ffi::mpv_node,
    _list: Box<ffi::mpv_node_list>,
    _values: Vec<ffi::mpv_node>,
    _keys: Vec<*mut c_char>,
    _strings: Vec<CString>,
}

impl OwnedNode {
    fn new(keys: &[&str], values: &[&str]) -> Result<Self, Error> {
        debug_assert!(keys.is_empty() || keys.len() == values.len());
        let strings = values
            .iter()
            .chain(keys)
            .map(|s| cstring(s))
            .collect::<Result<Vec<_>, _>>()?;
        let (vals, ks) = strings.split_at(values.len());
        let mut values: Vec<_> = vals
            .iter()
            .map(|s| ffi::mpv_node {
                u: ffi::mpv_node_u {
                    string: s.as_ptr().cast_mut(),
                },
                format: ffi::FORMAT_STRING,
            })
            .collect();
        let mut keys: Vec<_> = ks.iter().map(|s| s.as_ptr().cast_mut()).collect();
        let is_map = !keys.is_empty();
        let mut list = Box::new(ffi::mpv_node_list {
            num: c_int::try_from(values.len()).map_err(|_| Error::InvalidArgument)?,
            values: values.as_mut_ptr(),
            keys: if is_map {
                keys.as_mut_ptr()
            } else {
                ptr::null_mut()
            },
        });
        let node = ffi::mpv_node {
            u: ffi::mpv_node_u {
                list: &raw mut *list,
            },
            format: if is_map {
                ffi::FORMAT_NODE_MAP
            } else {
                ffi::FORMAT_NODE_ARRAY
            },
        };
        // Moving the Vecs/Box/CStrings into the struct keeps their heap
        // buffers, so the raw pointers above stay valid.
        Ok(Self {
            node,
            _list: list,
            _values: values,
            _keys: keys,
            _strings: strings,
        })
    }
}

/// An owned copy of an mpv value received in an event.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    None,
    Str(String),
    Flag(bool),
    Int(i64),
    Double(f64),
    Array(Vec<Node>),
    Map(Vec<(String, Node)>),
}

impl Node {
    /// Reads event data of the given format.
    ///
    /// # Safety
    /// `data` must point at a value of `format` as delivered by libmpv.
    pub unsafe fn from_data(format: c_int, data: *const c_void) -> Node {
        // SAFETY: the caller guarantees `data` matches `format`.
        unsafe {
            match format {
                ffi::FORMAT_STRING => Node::Str(lossy(*data.cast::<*const c_char>())),
                ffi::FORMAT_FLAG => Node::Flag(*data.cast::<c_int>() != 0),
                ffi::FORMAT_INT64 => Node::Int(*data.cast::<i64>()),
                ffi::FORMAT_DOUBLE => Node::Double(*data.cast::<f64>()),
                ffi::FORMAT_NODE => Node::from_node(&*data.cast::<ffi::mpv_node>()),
                _ => Node::None,
            }
        }
    }

    /// # Safety
    /// `node` must be a valid node tree owned by libmpv.
    pub(super) unsafe fn from_node(node: &ffi::mpv_node) -> Node {
        // SAFETY: the union field read matches `format`, as libmpv guarantees.
        unsafe {
            match node.format {
                ffi::FORMAT_STRING => Node::Str(lossy(node.u.string)),
                ffi::FORMAT_FLAG => Node::Flag(node.u.flag != 0),
                ffi::FORMAT_INT64 => Node::Int(node.u.int64),
                ffi::FORMAT_DOUBLE => Node::Double(node.u.double_),
                ffi::FORMAT_NODE_ARRAY | ffi::FORMAT_NODE_MAP => {
                    let list = &*node.u.list;
                    let len = usize::try_from(list.num).unwrap_or(0);
                    let values = if len == 0 {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(list.values, len)
                    };
                    if node.format == ffi::FORMAT_NODE_ARRAY {
                        Node::Array(values.iter().map(|v| Node::from_node(v)).collect())
                    } else {
                        let keys = std::slice::from_raw_parts(list.keys, len);
                        Node::Map(
                            keys.iter()
                                .zip(values)
                                .map(|(k, v)| (lossy(*k), Node::from_node(v)))
                                .collect(),
                        )
                    }
                }
                _ => Node::None,
            }
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Node::Double(v) => Some(v),
            Node::Int(v) => Some(v as f64),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Node::Int(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> bool {
        matches!(self, Node::Flag(true))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Node::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Node::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// # Safety
/// `s` must be NULL or a valid C string.
unsafe fn lossy(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: non-null C string per the caller's contract.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}
