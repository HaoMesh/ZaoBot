import { describe, expect, it } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import { BrowserRouter, useLocation } from 'react-router'
import { pushCleanUrl } from './url'

function LocationProbe() {
  const location = useLocation()
  return <div data-testid="location">{location.pathname + location.search}</div>
}

describe('pushCleanUrl', () => {
  it('用 pushState 导航并通知 Router', async () => {
    render(
      <BrowserRouter>
        <LocationProbe />
      </BrowserRouter>,
    )
    pushCleanUrl('/sites?view=certs')
    await waitFor(() =>
      expect(screen.getByTestId('location').textContent).toBe('/sites?view=certs'),
    )
    expect(window.location.pathname).toBe('/sites')
    expect(window.history.length).toBeGreaterThan(1)
  })
})
