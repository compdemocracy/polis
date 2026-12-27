import { useState, useRef, useCallback, useEffect } from 'react'
import PropTypes from 'prop-types'

/**
 * Parses file content to extract XIDs.
 * Supports CSV (with or without headers) and plain text (one per line).
 * @param {string} content - File content as text
 * @returns {string} - Newline-separated list of XIDs
 */
const parseFileContent = (content) => {
  if (!content || !content.trim()) {
    return ''
  }

  const lines = content.split(/\r?\n/).filter((line) => line.trim())
  if (lines.length === 0) {
    return ''
  }

  // Check if first line looks like CSV headers (e.g., "pid,xid", "xid", "XID", etc.)
  const firstLine = lines[0].toLowerCase()
  const hasHeaders =
    firstLine.includes('xid') ||
    firstLine.includes('pid') ||
    (firstLine.includes(',') && !firstLine.match(/^\d+/))

  // If headers detected, skip first line
  const dataLines = hasHeaders ? lines.slice(1) : lines

  const xids = []
  for (const line of dataLines) {
    const trimmed = line.trim()
    if (!trimmed || trimmed.startsWith('#')) continue // Skip empty lines and comments

    // If CSV format, extract XID
    if (line.includes(',')) {
      // Split by comma, handling quoted values
      const parts = []
      let current = ''
      let inQuotes = false

      for (let i = 0; i < line.length; i++) {
        const char = line[i]
        if (char === '"') {
          if (inQuotes && line[i + 1] === '"') {
            // Escaped quote
            current += '"'
            i++
          } else {
            // Toggle quote state
            inQuotes = !inQuotes
          }
        } else if (char === ',' && !inQuotes) {
          parts.push(current.trim())
          current = ''
        } else {
          current += char
        }
      }
      parts.push(current.trim()) // Add last part

      // If we have pid,xid format, use second column; otherwise use first
      if (parts.length >= 2) {
        // If first column is empty or numeric (pid), use second column (xid)
        // Otherwise use first column (assuming it's xid without pid)
        const firstIsEmpty = !parts[0] || parts[0].trim() === ''
        const firstIsNumeric = /^\d+$/.test(parts[0])
        const xid = firstIsEmpty || firstIsNumeric ? parts[1] : parts[0]
        if (xid && xid.trim()) {
          xids.push(xid.trim())
        }
      } else if (parts.length === 1) {
        // Single column, use it
        if (parts[0] && parts[0].trim()) {
          xids.push(parts[0].trim())
        }
      }
    } else {
      // Plain text, one XID per line
      xids.push(trimmed)
    }
  }

  // Remove duplicates and return as newline-separated string
  const uniqueXids = Array.from(new Set(xids.filter((xid) => xid && typeof xid === 'string')))
  return uniqueXids.join('\n')
}

const UploadXidsModal = ({ isOpen, onClose, onUpload, conversationId, busy = false }) => {
  const [xidsText, setXidsText] = useState('')
  const [isDragging, setIsDragging] = useState(false)
  const [isProcessing, setIsProcessing] = useState(false)
  const [replaceAll, setReplaceAll] = useState(false)
  const dialogRef = useRef(null)
  const fileInputRef = useRef(null)
  const readerRef = useRef(null)
  const textareaRef = useRef(null)

  // A modal dialog keeps focus inside and closes on Escape. Focus goes back to
  // the control that opened it, however it is closed.
  useEffect(() => {
    if (!isOpen) {
      // A successful upload also closes the dialog via its parent.
      setXidsText('')
      setIsDragging(false)
      setIsProcessing(false)
      setReplaceAll(false)
      return undefined
    }

    const dialog = dialogRef.current
    const opener = document.activeElement
    if (!dialog.open) {
      if (typeof dialog.showModal === 'function') {
        dialog.showModal()
      } else {
        dialog.setAttribute('open', '')
      }
    }

    return () => {
      readerRef.current?.abort()
      if (opener?.isConnected) {
        opener.focus()
      }
    }
  }, [isOpen])

  const handleFileRead = useCallback((file) => {
    if (!file) return

    readerRef.current?.abort()
    setIsProcessing(true)
    const reader = new FileReader()
    readerRef.current = reader
    reader.onload = (event) => {
      try {
        const content = event.target.result
        if (typeof content !== 'string') {
          throw new Error('File content is not text')
        }
        const parsedXids = parseFileContent(content)
        // Ensure we always set a string
        if (typeof parsedXids !== 'string') {
          throw new Error('Parsing failed: expected string result')
        }
        setXidsText(parsedXids)
      } catch (error) {
        alert(`Error reading file: ${error.message}`)
      } finally {
        setIsProcessing(false)
      }
    }
    reader.onerror = () => {
      alert('Error reading file')
      setIsProcessing(false)
    }
    reader.readAsText(file)
  }, [])

  const handleFileSelect = (e) => {
    const file = e.target.files?.[0]
    if (file && !busy) {
      handleFileRead(file)
    }
    // Reset input so same file can be selected again
    if (fileInputRef.current) {
      fileInputRef.current.value = ''
    }
  }

  const handleDragOver = (e) => {
    e.preventDefault()
    e.stopPropagation()
    setIsDragging(true)
  }

  const handleDragLeave = (e) => {
    e.preventDefault()
    e.stopPropagation()
    setIsDragging(false)
  }

  const handleDrop = (e) => {
    e.preventDefault()
    e.stopPropagation()
    setIsDragging(false)

    const file = e.dataTransfer.files?.[0]
    if (file && !busy) {
      handleFileRead(file)
    }
  }

  const handleUpload = () => {
    // Parse textarea content into array of XIDs
    const xids = xidsText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line.length > 0)

    if (xids.length === 0) {
      alert('Please enter at least one XID')
      return
    }

    if (onUpload) {
      onUpload(xids, replaceAll)
    }
  }

  const handleClose = () => {
    if (!busy) onClose()
  }

  const handleOverlayClick = (e) => {
    // Clicks inside the panel bubble up to here; only the overlay itself closes
    if (e.target === e.currentTarget) {
      handleClose()
    }
  }

  if (!isOpen) {
    return null
  }

  return (
    <dialog
      ref={dialogRef}
      className="xids-dialog"
      aria-labelledby="xids-upload-title"
      onCancel={(e) => {
        if (busy) e.preventDefault()
      }}
      onClose={handleClose}>
      <div className="xids-overlay" role="presentation" onClick={handleOverlayClick}>
        <div className="xids-panel">
          <div className="xids-header">
            <h3 id="xids-upload-title">Upload XIDs</h3>
            <button
              type="button"
              className="admin-button xids-close"
              disabled={busy}
              aria-label="Close"
              onClick={handleClose}>
              ✕
            </button>
          </div>

          <div className="xids-body">
            <p className="admin-muted">
              Upload a file or paste a list of XIDs to allow. Supports CSV files (with or without
              headers) and plain text files (one XID per line).
            </p>

            {/* The label opens the file picker and is also the drop target */}
            <label
              htmlFor="xids-upload-file"
              className={isDragging ? 'xids-drop xids-drop-over' : 'xids-drop'}
              onDragOver={handleDragOver}
              onDragLeave={handleDragLeave}
              onDrop={handleDrop}>
              <input
                ref={fileInputRef}
                id="xids-upload-file"
                className="admin-sr-only"
                type="file"
                accept=".csv,.txt,.text"
                disabled={busy}
                onChange={handleFileSelect}
              />
              {isProcessing ? (
                <span>Processing file...</span>
              ) : (
                <>
                  <span>
                    {isDragging ? 'Drop file here' : 'Click to browse or drag and drop file here'}
                  </span>
                  <span className="admin-muted">Supports CSV and text files</span>
                </>
              )}
            </label>

            <label htmlFor="xids-upload-text" className="xids-label">
              Allowed XIDs
            </label>
            <textarea
              ref={textareaRef}
              id="xids-upload-text"
              className="admin-input xids-text"
              value={xidsText}
              readOnly={busy || isProcessing}
              onChange={(e) => setXidsText(e.target.value)}
              placeholder="Paste XIDs here, one per line, or upload a file above"
            />

            <label htmlFor="replaceAll" className="xids-replace">
              <input
                type="checkbox"
                id="replaceAll"
                checked={replaceAll}
                disabled={busy}
                onChange={(e) => setReplaceAll(e.target.checked)}
              />
              <span>Replace all existing XIDs</span>
            </label>
          </div>

          <div className="xids-footer">
            <button type="button" className="admin-button" disabled={busy} onClick={handleClose}>
              Cancel
            </button>
            <button
              type="button"
              className="admin-button admin-primary"
              onClick={handleUpload}
              disabled={busy || isProcessing || !xidsText.trim()}>
              {busy ? 'Uploading…' : 'Upload XIDs'}
            </button>
          </div>
        </div>
      </div>
    </dialog>
  )
}

UploadXidsModal.propTypes = {
  isOpen: PropTypes.bool.isRequired,
  busy: PropTypes.bool,
  onClose: PropTypes.func.isRequired,
  onUpload: PropTypes.func.isRequired,
  conversationId: PropTypes.string
}

export default UploadXidsModal
