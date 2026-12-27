import { useEffect, useRef, useState } from 'react'

// A selection replaces the previous file immediately, including when the new file
// cannot be read. A late FileReader event must never re-enable an older upload.
export function useCsvFile(maxMB) {
  const reader = useRef(null)
  const [csvText, setCsvText] = useState('')
  const [fileError, setFileError] = useState('')

  useEffect(() => () => reader.current?.abort(), [])

  const selectFile = (event) => {
    const file = event.target.files[0]
    reader.current?.abort()
    reader.current = null
    setCsvText('')
    setFileError('')
    if (!file) return
    if (maxMB && file.size > maxMB * 1024 * 1024) {
      setFileError(`Choose a CSV file no larger than ${maxMB} MB.`)
      return
    }

    const next = new FileReader()
    reader.current = next
    next.onload = (event) => {
      if (reader.current !== next) return
      reader.current = null
      const text = event.target.result
      if (text.trim()) setCsvText(text)
      else setFileError('This file is empty. Choose another CSV file.')
    }
    next.onerror = () => {
      if (reader.current !== next) return
      reader.current = null
      setFileError('Could not read this file. Choose another CSV file.')
    }
    next.readAsText(file)
  }
  return { csvText, selectFile, fileError }
}
