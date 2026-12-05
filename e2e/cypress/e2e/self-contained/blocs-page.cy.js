const PAGE = '/blocs_preview/r2blocsfixture'
const ROUTE = '**/api/v3/delphi/blocs*'
const FIXTURE = '../client-topic-report/test/blocs.fixture.json'
describe('Blocs preview page', () => {
  let external
  beforeEach(() => {
    external = []
    cy.intercept({ url: /^(?!https?:\/\/(?:localhost|127\.0\.0\.1)(?::\d+)?\/)[a-z]+:\/\// }, req => {
      external.push(req.url)
      req.destroy()
    })
    cy.intercept('POST', '**/api/v3/clientErrors*', { statusCode: 204, body: '' })
  })
  function answerWith(mutate = d => d) {
    cy.readFile(FIXTURE).then(doc => {
      cy.intercept('GET', ROUTE, { statusCode: 200, body: mutate(doc) }).as('blocs')
    })
  }
  it('shows named votes, orientation, sample counts and a keyboard control at 390 px', () => {
    cy.viewport(390, 844)
    answerWith()
    cy.visit(PAGE)
    cy.wait('@blocs').its('request.headers').should('not.have.property', 'authorization')
    cy.get('h1').should('have.text', 'Sets of statements that reveal blocs.')
    cy.contains('4 of 300 eligible people drawn').should('be.visible')
    cy.get('.statement-row .statement').should('have.length', 3)
    cy.get('.strip .pass').should('exist')
    cy.get('.strip .missing').should('exist')
    cy.get('.strip').each(strip => expect(strip[0].getBoundingClientRect().height).to.equal(48))
    cy.contains('For this bloc: disagree').should('be.visible')
    cy.get('#bloc-choice').focus().should('have.focus').select('0')
    cy.get('.where circle.consistent_for').should('have.length', 1)
    cy.window().should(win => {
      expect(win.document.documentElement.scrollWidth).to.be.at.most(win.innerWidth)
      for (const el of win.document.querySelectorAll('p, label, figcaption, span, select')) {
        expect(parseFloat(win.getComputedStyle(el).fontSize)).to.be.at.least(13)
      }
    })
    cy.screenshot("blocs-phone")
    cy.viewport(1280, 900)
    cy.screenshot("blocs-desktop")
    cy.reload()
    cy.get('h1').should('be.visible')
    cy.then(() => expect(external.filter(url => !url.includes('queue.simpleanalyticscdn.com'))).to.deep.equal([]))
  })
  it('escapes text, reports withheld sets and preserves unknown freshness', () => {
    answerWith(doc => {
      doc.sets = []; doc.withheld_sets = 1; doc.introductory_statements = [null, null]
      doc.drawing = []; doc.statements[0].text = '<script>throw new Error("unsafe")</script>'
      return doc
    })
    cy.visit(PAGE)
    cy.contains('1 sets withheld').should('be.visible')
    cy.contains('Freshness unknown').should('be.visible')
    cy.contains('No drawable map').should('be.visible')
    cy.get('#bloc-choice').should('not.exist')
  })
  for (const [statusCode, body, words] of [
    [200, { reason: 'not_stored' }, 'No blocs analysis is stored'],
    [404, { message: 'polis_err_blocs_version_not_found' }, 'This saved capture is not available'],
    [422, {}, 'too large to send'],
    [500, {}, 'could not be read'],
    [503, {}, 'preview is busy']
  ]) {
    it(`shows the ${statusCode} response`, () => {
      cy.intercept('GET', ROUTE, { statusCode, body })
      cy.visit(PAGE)
      cy.contains('[role=status]', words, { timeout: 15000 }).should('be.visible')
    })
  }
})
