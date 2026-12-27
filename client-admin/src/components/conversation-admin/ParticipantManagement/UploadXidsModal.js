import { Box, Text } from 'theme-ui'
import { useState, useRef, useCallback } from 'react'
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

const UploadXidsModal = ({ isOpen, onClose, onUpload, conversationId }) => {
  const [xidsText, setXidsText] = useState('')
  const [isDragging, setIsDragging] = useState(false)
  const [isProcessing, setIsProcessing] = useState(false)
  const [replaceAll, setReplaceAll] = useState(false)
  const fileInputRef = useRef(null)
  const textareaRef = useRef(null)

  const handleFileRead = useCallback((file) => {
    if (!file) return

    setIsProcessing(true)
    const reader = new FileReader()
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
    if (file) {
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
    if (file) {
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
    setXidsText('')
    setIsDragging(false)
    setReplaceAll(false)
    onClose()
  }

  if (!isOpen) {
    return null
  }

  return (
    <Box className="xids-overlay" onClick={handleClose}>
      <Box className="xids-panel" onClick={(e) => e.stopPropagation()}>
        {/* Header */}
        <div className="xids-header">
          <h3>Upload XIDs</h3>
          <button className="admin-button xids-close" aria-label="Close" onClick={handleClose}>
            ✕
          </button>
        </div>

        {/* Content */}
        <div className="xids-body">
          <p className="admin-muted">
            Upload a file or paste a list of XIDs to allow. Supports CSV files (with or without
            headers) and plain text files (one XID per line).
          </p>

          {/* Drop zone */}
          <Box
            onDragOver={handleDragOver}
            onDragLeave={handleDragLeave}
            onDrop={handleDrop}
            className={isDragging ? 'xids-drop xids-drop-over' : 'xids-drop'}
            onClick={() => fileInputRef.current?.click()}>
            <input
              ref={fileInputRef}
              type="file"
              accept=".csv,.txt,.text"
              onChange={handleFileSelect}
              style={{ display: 'none' }}
            />
            {isProcessing ? (
              <span className="xids-drop-note">Processing file...</span>
            ) : (
              <>
                <span className="xids-drop-text">
                  {isDragging ? 'Drop file here' : 'Click to browse or drag and drop file here'}
                </span>
                <span className="xids-drop-note">Supports CSV and text files</span>
              </>
            )}
          </Box>

          {/* Text input */}
          <div className="xids-field">
            <Text as="label" className="xids-label">
              Allowed XIDs
            </Text>
            <textarea
              ref={textareaRef}
              className="admin-input xids-text"
              value={xidsText}
              onChange={(e) => setXidsText(e.target.value)}
              placeholder="Paste XIDs here, one per line, or upload a file above"
            />
          </div>

          {/* Replace all checkbox */}
          <div className="xids-replace">
            <div className="xids-replace-box">
              <input
                type="checkbox"
                id="replaceAll"
                checked={replaceAll}
                onChange={(e) => setReplaceAll(e.target.checked)}
              />
            </div>
            <div className="xids-replace-text">
              <Text as="label" htmlFor="replaceAll" className="xids-replace-label">
                Replace all existing XIDs
              </Text>
            </div>
          </div>
        </div>

        {/* Footer */}
        <div className="xids-footer">
          <button className="admin-button" onClick={handleClose}>
            Cancel
          </button>
          <button
            className="admin-button admin-primary"
            onClick={handleUpload}
            disabled={!xidsText.trim()}>
            Upload XIDs
          </button>
        </div>
      </Box>
    </Box>
  )
}

UploadXidsModal.propTypes = {
  isOpen: PropTypes.bool.isRequired,
  onClose: PropTypes.func.isRequired,
  onUpload: PropTypes.func.isRequired,
  conversationId: PropTypes.string
}

export default UploadXidsModal
