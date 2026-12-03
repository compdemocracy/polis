// The colour map page, /topicColorMap/<report id>, in a real browser with every
// non-local host blocked. The topic map route is answered with the stored
// documents topic-map-page.cy.js describes, so this checks the page, not a
// stored run.

const DOCUMENT = 'topic-map-biodiversity.json'
const HELD_BACK = 'topic-map-biodiversity-held-back.json'
const REPORT_ID = 'r2topicmapfixture'
const NO_TOPIC = '#b4b9c1'

const LOCAL_HOST = String.raw`(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?`
const NON_LOCAL_URL = new RegExp(String.raw`^(?!https?://${LOCAL_HOST}/)[a-z][a-z0-9+.-]*://`, 'i')
// Closing beacons of pages that specs before this one loaded (topic-map-page.cy.js).
const OTHER_PAGES_BEACON = 'https://queue.simpleanalyticscdn.com/append'

describe('Topic colour map page', () => {
  let blocked
  let asked

  beforeEach(() => {
    blocked = []
    asked = []
    cy.intercept({ url: NON_LOCAL_URL }, (req) => {
      blocked.push(req.url)
      req.destroy()
    })
    cy.intercept({ method: 'GET', url: /\/api\// }, (req) => {
      asked.push({ url: req.url, authorization: req.headers.authorization })
    })
  })

  function answerWith(response) {
    cy.intercept('GET', '**/api/v3/delphi/topicMap*', (req) => {
      asked.push({ url: req.url, authorization: req.headers.authorization })
      req.reply(response)
    }).as('topicMap')
  }

  function expectOnlyTheMapAsked(query) {
    // Late requests (the font) fire after the first drawing.
    cy.wait(1000)
    cy.then(() => {
      expect(blocked.filter((url) => url !== OTHER_PAGES_BEACON), 'requests to other hosts').to.deep.equal([])
      expect(asked, 'the map, asked for once').to.have.length(1)
      const url = new URL(asked[0].url)
      expect(url.pathname).to.equal('/api/v3/delphi/topicMap')
      expect([...url.searchParams.entries()]).to.deep.equal(query)
      expect(asked[0].authorization, 'no credential').to.equal(undefined)
    })
  }

  function expectDrawn(doc) {
    cy.get('#color-map[data-drawn]', { timeout: 30000 })
    cy.get('#color-map path[data-topic]').should('have.length', doc.topics.length)
    cy.get('#color-map circle').should('have.length', doc.points.x.length)
    cy.get('#color-map text').should('have.length.greaterThan', 0)
    cy.get('#color-map [role=status]').should('not.be.visible')
    cy.window().should((win) => {
      const roboto = [...win.document.fonts].filter((f) => f.family.replace(/"/g, '') === 'Roboto')
      expect(roboto.map((f) => f.status), 'the font loaded').to.deep.equal(['loaded'])
      expect(win.document.documentElement.scrollWidth, 'nothing wider than the window').to.be.at.most(win.innerWidth)
    })
  }

  it('draws every topic as an area, every comment as a point, and asks for nothing but the map', () => {
    cy.fixture(DOCUMENT).then((doc) => {
      answerWith({ statusCode: 200, body: doc })
      cy.visit(`/topicColorMap/${REPORT_ID}`)
      expectDrawn(doc)
      cy.get('body').should('have.css', 'background-color', 'rgb(255, 255, 255)')
      expectOnlyTheMapAsked([['report_id', REPORT_ID]])
    })
  })

  it('draws at the width of a phone, and a topic with no room for its name says it when tapped', () => {
    cy.viewport(390, 844)
    cy.fixture(DOCUMENT).then((doc) => {
      // A name that fits nowhere.
      const long = { ...doc, topics: doc.topics.map((t, i) => (i === 0 ? { ...t, name: `0_0: ${'W'.repeat(80)}` } : t)) }
      answerWith({ statusCode: 200, body: long })
      cy.visit(`/topicColorMap/${REPORT_ID}`)
      expectDrawn(long)
      cy.get('#color-map [data-part=unnamed]').should('not.be.visible')
      cy.get('#color-map path[data-topic=0]').trigger('pointerdown', { force: true })
      // Not 'be.visible': taps pass through the note to the map under it, which Cypress takes for being covered.
      cy.get('#color-map [data-part=unnamed]').should('contain.text', 'W'.repeat(80)).and('not.have.attr', 'hidden')
    })
  })

  it('held-back comments are bare grey points; ?job_id names the run', () => {
    cy.fixture(HELD_BACK).then((doc) => {
      answerWith({ statusCode: 200, body: doc })
      cy.visit(`/topicColorMap/${REPORT_ID}?job_id=f5387f40-25d2-478e-82fe-19f4b2fb5984`)
      expectDrawn(doc)
      const inNone = doc.points.x.filter((_, k) => doc.points.topic.every((row) => row[k] < 0)).length
      expect(inNone).to.be.at.least(doc.points.moderatedOut)
      cy.get(`#color-map circle[fill="${NO_TOPIC}"]`).should('have.length', inNone)
      expectOnlyTheMapAsked([
        ['report_id', REPORT_ID],
        ['job_id', 'f5387f40-25d2-478e-82fe-19f4b2fb5984'],
      ])
    })
  })

  it('says why when there is no map', () => {
    answerWith({ statusCode: 200, body: { status: 'success', reason: 'not_stored', message: 'The Delphi run has no stored topic map' } })
    cy.visit(`/topicColorMap/${REPORT_ID}`)
    cy.contains('#color-map [role=status]', 'No topic map is stored for this report yet.', { timeout: 20000 })
    cy.get('#color-map svg').should('not.be.visible')
    expectOnlyTheMapAsked([['report_id', REPORT_ID]])
  })
})
