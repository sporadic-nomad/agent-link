use super::*;

pub(super) fn validate_json(value: &Value, max: usize) -> crate::Result<()> {
    // Validate nesting before serde's recursive serializer. This traversal does not
    // allocate and stops after a frame's worth of minimum encoded bytes.
    fn validate(value: &Value, depth: usize, remaining: &mut usize) -> bool {
        if depth > 64 {
            return false;
        }
        let cost = match value {
            Value::String(text) => text.len().saturating_add(2),
            _ => 1,
        };
        if cost > *remaining {
            return false;
        }
        *remaining -= cost;
        match value {
            Value::Array(values) => values.iter().all(|v| validate(v, depth + 1, remaining)),
            Value::Object(values) => values.iter().all(|(key, v)| {
                let cost = key.len().saturating_add(3);
                if cost > *remaining {
                    return false;
                }
                *remaining -= cost;
                validate(v, depth + 1, remaining)
            }),
            _ => true,
        }
    }
    if !validate(value, 0, &mut (max - 1)) {
        return Err(Error::InvalidInput(
            "ACP JSON exceeds frame or nesting limits".into(),
        ));
    }
    Ok(())
}

/// Serializes without allocating beyond the frame budget, even for oversized input.
pub(super) fn encode(value: &Value, max: usize) -> crate::Result<String> {
    validate_json(value, max)?;
    struct Capped {
        bytes: Vec<u8>,
        max: usize,
    }
    impl Write for Capped {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.max - self.bytes.len() {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Capped {
        bytes: Vec::new(),
        max: max - 1,
    };
    serde_json::to_writer(&mut sink, value).map_err(|_| Error::InputTooLarge {
        size: max.saturating_add(1),
        limit: max,
    })?;
    String::from_utf8(sink.bytes).map_err(|_| Error::InvalidInput("invalid JSON encoding".into()))
}

pub(super) fn validate_limits(l: AcpLimits) -> crate::Result<()> {
    if [
        l.max_frame_bytes,
        l.pending_requests,
        l.pending_bytes,
        l.control_capacity,
        l.control_bytes,
        l.approvals,
        l.approval_bytes,
        l.events,
        l.event_bytes,
    ]
    .iter()
    .any(|&n| n == 0 || n > isize::MAX as usize / 32)
        || [
            (l.pending_requests, std::mem::size_of::<Pending>()),
            (l.control_capacity, std::mem::size_of::<Pending>()),
            (l.events, std::mem::size_of::<QueuedEvent>()),
            (l.approvals, std::mem::size_of::<Offered>()),
        ]
        .iter()
        .any(|(count, size)| {
            count
                .checked_mul(*size)
                .is_none_or(|n| n > isize::MAX as usize)
        })
        || l.max_frame_bytes < 128
        || l.control_capacity < 2
        || l.control_bytes < l.max_frame_bytes * 2
        || l.pending_bytes < l.max_frame_bytes
        || l.approval_timeout.is_zero()
        || l.control_timeout.is_zero()
        || Instant::now().checked_add(l.approval_timeout).is_none()
        || Instant::now().checked_add(l.control_timeout).is_none()
    {
        return Err(Error::InvalidInput("invalid ACP lifecycle limits".into()));
    }
    Ok(())
}
